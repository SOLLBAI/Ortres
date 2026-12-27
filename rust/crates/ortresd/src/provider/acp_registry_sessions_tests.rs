#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::FutureExt as _;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use ortres_orchestration::thread_message_intake::ThreadLaunchResult;
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::make;
use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use tokio::sync::broadcast;

use super::*;
use crate::project::agent_session_importer::BoxError;
use crate::provider::provider_instance_registry::ManagedServerProvider;
use crate::provider::provider_registry::make_manual_provider_maintenance_capabilities;

const DRIVER: &str = "acpRegistry";

/// What the services answer and what they were asked.
struct World {
    project: Mutex<Result<Option<Value>, &'static str>>,
    instance: AtomicBool,
    snapshot: Mutex<Value>,
    /// One answer per read, in order; the last one stays.
    shells: Mutex<Vec<Result<Option<Value>, &'static str>>>,
    launch_fails: AtomicBool,
    startup_fails: AtomicBool,
    history_fails: AtomicBool,
    launches: Mutex<Vec<Value>>,
    histories: Mutex<Vec<(String, String)>>,
}

impl Default for World {
    fn default() -> Self {
        Self {
            project: Mutex::new(Ok(Some(json!({ "workspaceRoot": "/work" })))),
            instance: AtomicBool::new(true),
            snapshot: Mutex::new(json!({ "nativeSessions": { "canLoad": true } })),
            shells: Mutex::new(vec![Ok(None)]),
            launch_fails: AtomicBool::new(false),
            startup_fails: AtomicBool::new(false),
            history_fails: AtomicBool::new(false),
            launches: Mutex::default(),
            histories: Mutex::default(),
        }
    }
}

struct Services(Arc<World>);

impl ImportProjects for Services {
    fn get_by_id<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<Value>, BoxError>> {
        let project = self.0.project.lock().unwrap().clone();
        async move { project.map_err(Into::into) }.boxed()
    }
}

impl ProviderInstanceRegistry for Services {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderInstance> {
        if !self.0.instance.load(Ordering::SeqCst) {
            return None;
        }
        let world = Arc::clone(&self.0);
        let get_snapshot: crate::provider::provider_instance_registry::SnapshotEffect =
            Arc::new(move || {
                let snapshot = world.snapshot.lock().unwrap().clone();
                futures::future::ready(snapshot).boxed()
            });
        Some(ProviderInstance {
            instance_id: instance_id.to_owned(),
            driver_kind: DRIVER.to_owned(),
            enabled: true,
            display_name: Arc::new(|| None),
            accent_color: Arc::new(|| None),
            snapshot: ManagedServerProvider {
                get_snapshot: Arc::clone(&get_snapshot),
                refresh: get_snapshot,
                stream_changes: Arc::new(|| futures::stream::empty().boxed()),
                is_awaiting_first_check: None,
                resolve_maintenance: Arc::new(|_| {
                    let capabilities = make_manual_provider_maintenance_capabilities(DRIVER);
                    futures::future::ready(capabilities).boxed()
                }),
            },
            snapshot_for_cwd: None,
            workspace_rescans: None,
            refresh_models: None,
            invalidate_caches: None,
            after_update: None,
            driver_members: Arc::new(()),
        })
    }

    fn list_instances(&self) -> Vec<ProviderInstance> {
        Vec::new()
    }

    fn list_unavailable(&self) -> Vec<Value> {
        Vec::new()
    }

    fn stream_changes(&self) -> BoxStream<'static, ()> {
        futures::stream::empty().boxed()
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        broadcast::channel(1).1
    }
}

impl SessionThreads for Services {
    fn get_thread_shell<'a>(
        &'a self,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, WriteCause>> {
        let mut shells = self.0.shells.lock().unwrap();
        let shell = if shells.len() > 1 {
            shells.remove(0)
        } else {
            shells[0].clone()
        };
        async move { shell.map_err(Into::into) }.boxed()
    }
}

impl ThreadLaunches for Services {
    fn launch<'a>(
        &'a self,
        input: &'a Value,
    ) -> BoxFuture<'a, Result<ThreadLaunchResult, ThreadLaunchFailure>> {
        self.0.launches.lock().unwrap().push(input.clone());
        let failed = self.0.launch_fails.load(Ordering::SeqCst);
        async move {
            if failed {
                return Err(ThreadLaunchFailure::ProviderInstanceDisabled(
                    "disabled".into(),
                ));
            }
            Ok(ThreadLaunchResult {
                thread_id: input["threadId"].as_str().unwrap().to_owned(),
                projection: Value::Null,
                resumed: false,
                sequence: None,
            })
        }
        .boxed()
    }
}

impl StartupCommands for Services {
    fn enqueue_command<'a>(
        &'a self,
        command: BoxFuture<'a, Result<(), WriteCause>>,
    ) -> BoxFuture<'a, Result<(), WriteCause>> {
        if self.0.startup_fails.load(Ordering::SeqCst) {
            return async { Err("startup failed".into()) }.boxed();
        }
        command
    }
}

impl SessionHistory for Services {
    fn import_native_history<'a>(
        &'a self,
        thread_id: &'a str,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Result<(), WriteCause>> {
        self.0
            .histories
            .lock()
            .unwrap()
            .push((thread_id.to_owned(), workspace_root.to_owned()));
        let failed = self.0.history_fails.load(Ordering::SeqCst);
        async move {
            if failed {
                return Err("unreadable".into());
            }
            Ok(())
        }
        .boxed()
    }
}

struct Fixture {
    world: Arc<World>,
    sessions: Arc<AcpRegistrySessions>,
}

fn fixture() -> Fixture {
    let connection = Connection::open_in_memory().unwrap();
    run_migrations(
        &connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    let world = Arc::new(World::default());
    let services = || Arc::new(Services(Arc::clone(&world)));
    let sessions = Arc::new(AcpRegistrySessions {
        projects: services(),
        provider_instances: services(),
        has_session_management: Arc::new(|_| true),
        get_providers: Arc::new(|| {
            let providers = vec![json!({
                "instanceId": "acp",
                "models": [{ "slug": "first" }, { "slug": "chosen", "isDefault": true }],
            })];
            futures::future::ready(providers).boxed()
        }),
        coordinator: make(),
        thread_management: services(),
        thread_launch: services(),
        startup: services(),
        agent_session_importer: services(),
        sql: SqlClient::new(connection),
    });
    Fixture { world, sessions }
}

fn input() -> AcpRegistryImportSessionInput {
    AcpRegistryImportSessionInput {
        instance_id: "acp".to_owned(),
        project_id: "project".to_owned(),
        session_id: "session".to_owned(),
        title: None,
        updated_at: None,
    }
}

fn thread_id() -> String {
    imported_thread_id(DRIVER, "acp", "session")
}

fn imported(thread_id: String, imported: bool) -> AcpRegistryImportSessionResult {
    AcpRegistryImportSessionResult {
        thread_id,
        imported,
    }
}

async fn refused(fixture: &Fixture) -> (String, String) {
    let error = fixture.sessions.import_session(input()).await.unwrap_err();
    (error.reason, error.message)
}

fn pair(reason: &str, message: &str) -> (String, String) {
    (reason.to_owned(), message.to_owned())
}

/// A thread bound to the native session, last updated at `updated_at`.
async fn own(fixture: &Fixture, thread_id: &str, updated_at: &str, deleted_at: Option<&str>) {
    let payload = json!({ "nativeThreadRef": { "nativeId": "session" } }).to_string();
    fixture
        .sessions
        .sql
        .run(|connection| {
            connection
                .execute(
                    "INSERT INTO orchestration_v2_projection_threads (thread_id, project_id, title,
                        default_provider, runtime_mode, interaction_mode, created_at, updated_at,
                        deleted_at, payload_json)
                     VALUES (?1, 'project', 't', 'acp', 'full-access', 'default', ?2, ?2, ?3, '{}')",
                    rusqlite::params![thread_id, updated_at, deleted_at],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO orchestration_v2_projection_provider_threads (provider_thread_id,
                        thread_id, provider, driver, provider_instance_id, status, updated_at,
                        payload_json)
                     VALUES (?1, ?1, 'acp', ?2, 'acp', 'idle', ?3, ?4)",
                    rusqlite::params![thread_id, DRIVER, updated_at, payload],
                )
                .unwrap();
        })
        .await;
}

#[tokio::test]
async fn finds_the_latest_thread_that_owns_the_session() {
    let fixture = fixture();
    let find = || fixture.sessions.find_owner(DRIVER, "acp", "session");
    assert_eq!(find().await.unwrap(), None);
    own(&fixture, "older", "2026-01-01T00:00:00.000Z", None).await;
    own(&fixture, "newer", "2026-01-02T00:00:00.000Z", None).await;
    own(
        &fixture,
        "gone",
        "2026-01-03T00:00:00.000Z",
        Some("2026-01-04T00:00:00.000Z"),
    )
    .await;
    assert_eq!(find().await.unwrap().as_deref(), Some("newer"));
    let other = fixture
        .sessions
        .find_owner(DRIVER, "other", "session")
        .await;
    assert_eq!(other.unwrap(), None);

    let drop = "DROP TABLE orchestration_v2_projection_provider_threads";
    let sql = &fixture.sessions.sql;
    sql.run(|connection| connection.execute_batch(drop).unwrap())
        .await;
    let error = find().await.unwrap_err();
    assert_eq!(error.reason, "session_import_failed");
    assert_eq!(error.message, "Could not inspect ACP session ownership.");
}

#[tokio::test]
async fn refuses_a_project_or_instance_that_cannot_be_used() {
    let fixture = fixture();
    *fixture.world.project.lock().unwrap() = Err("down");
    assert_eq!(
        refused(&fixture).await,
        pair("project_not_found", "Project project is unavailable.")
    );
    *fixture.world.project.lock().unwrap() = Ok(None);
    assert_eq!(
        refused(&fixture).await,
        pair("project_not_found", "Project project was not found.")
    );
    *fixture.world.project.lock().unwrap() = Ok(Some(json!({ "workspaceRoot": "/work" })));
    fixture.world.instance.store(false, Ordering::SeqCst);
    assert_eq!(
        refused(&fixture).await,
        pair("instance_not_found", "Provider instance acp was not found.")
    );
    fixture.world.instance.store(true, Ordering::SeqCst);
    *fixture.world.snapshot.lock().unwrap() = json!({ "nativeSessions": { "canList": true } });
    assert_eq!(
        refused(&fixture).await,
        pair(
            "session_resume_unsupported",
            "The ACP agent cannot load or resume native sessions."
        )
    );
}

#[tokio::test]
async fn refuses_an_instance_without_session_management() {
    let mut fixture = fixture();
    let sessions = Arc::get_mut(&mut fixture.sessions).unwrap();
    sessions.has_session_management =
        Arc::new(|instance| acp_session_management(instance).is_some());
    assert_eq!(
        refused(&fixture).await,
        pair(
            "session_list_unsupported",
            "Provider instance acp does not expose ACP session management."
        )
    );
}

#[tokio::test]
async fn launches_a_thread_for_the_session_and_copies_its_history() {
    let fixture = fixture();
    *fixture.world.snapshot.lock().unwrap() = json!({ "nativeSessions": { "canResume": true } });
    let result = fixture.sessions.import_session(input()).await.unwrap();
    assert_eq!(result, imported(thread_id(), true));
    let mut launch = fixture.world.launches.lock().unwrap()[0].clone();
    let command_id = launch.as_object_mut().unwrap().remove("commandId").unwrap();
    assert!(uuid::Uuid::parse_str(command_id.as_str().unwrap()).is_ok());
    assert_eq!(
        launch,
        json!({
            "threadId": thread_id(),
            "projectId": "project",
            "title": "Imported ACP session",
            "modelSelection": { "instanceId": "acp", "model": "chosen" },
            "runtimeMode": "approval-required",
            "interactionMode": "default",
            "workspaceStrategy": { "type": "root" },
            "importedNativeThread": {
                "ref": { "driver": DRIVER, "nativeId": "session", "strength": "strong" },
                "metadata": { "itemIdentityVersion": 2 },
            },
            "createdBy": "user",
            "creationSource": "web",
        })
    );
    assert_eq!(
        *fixture.world.histories.lock().unwrap(),
        [(thread_id(), "/work".to_owned())]
    );
}

#[tokio::test]
async fn keeps_the_title_and_time_and_a_thread_without_its_history() {
    let mut fixture = fixture();
    Arc::get_mut(&mut fixture.sessions).unwrap().get_providers =
        Arc::new(|| futures::future::ready(Vec::new()).boxed());
    fixture.world.history_fails.store(true, Ordering::SeqCst);
    let given = AcpRegistryImportSessionInput {
        title: Some(Some("Mine".to_owned())),
        updated_at: Some(Some("yesterday".to_owned())),
        ..input()
    };
    let result = fixture.sessions.import_session(given).await.unwrap();
    assert_eq!(result, imported(thread_id(), true));
    let launch = fixture.world.launches.lock().unwrap()[0].clone();
    assert_eq!(launch["title"], "Mine");
    assert_eq!(launch["modelSelection"]["model"], "default");
    assert_eq!(
        launch["importedNativeThread"]["metadata"],
        json!({ "itemIdentityVersion": 2, "title": "Mine", "updatedAt": "yesterday" })
    );
}

#[tokio::test]
async fn passes_a_null_title_and_time_on_as_null() {
    let fixture = fixture();
    let given = AcpRegistryImportSessionInput {
        title: Some(None),
        updated_at: Some(None),
        ..input()
    };
    fixture.sessions.import_session(given).await.unwrap();
    let launch = fixture.world.launches.lock().unwrap()[0].clone();
    assert_eq!(launch["title"], "Imported ACP session");
    assert_eq!(
        launch["importedNativeThread"]["metadata"],
        json!({ "itemIdentityVersion": 2, "title": null, "updatedAt": null })
    );
}

#[tokio::test]
async fn answers_with_the_thread_that_already_owns_the_session() {
    let fixture = fixture();
    own(&fixture, "elsewhere", "2026-01-01T00:00:00.000Z", None).await;
    let result = fixture.sessions.import_session(input()).await.unwrap();
    assert_eq!(result, imported("elsewhere".to_owned(), false));
    assert_eq!(fixture.world.launches.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn repairs_an_imported_thread_that_lacks_its_history() {
    let fixture = fixture();
    let shell = |origin: Value, run: Value| {
        Ok(Some(json!({ "historyOrigin": origin, "latestRunId": run })))
    };
    for (origin, run, repaired) in [
        (Value::Null, Value::Null, true),
        (json!("v1_import"), Value::Null, false),
        (Value::Null, json!("run"), false),
    ] {
        *fixture.world.shells.lock().unwrap() = vec![shell(origin, run)];
        let result = fixture.sessions.import_session(input()).await.unwrap();
        assert_eq!(result, imported(thread_id(), repaired));
    }
    assert_eq!(fixture.world.launches.lock().unwrap().len(), 0);
    assert_eq!(fixture.world.histories.lock().unwrap().len(), 3);

    fixture.world.history_fails.store(true, Ordering::SeqCst);
    assert_eq!(
        refused(&fixture).await,
        pair(
            "session_import_failed",
            "Could not import the ACP session history."
        )
    );
    *fixture.world.shells.lock().unwrap() = vec![Err("down")];
    assert_eq!(
        refused(&fixture).await,
        pair(
            "session_import_failed",
            "Could not inspect the imported ACP session mapping."
        )
    );
}

#[tokio::test]
async fn takes_a_raced_import_over_a_failed_launch() {
    let fixture = fixture();
    fixture.world.launch_fails.store(true, Ordering::SeqCst);
    *fixture.world.shells.lock().unwrap() = vec![Ok(None), Ok(Some(json!({})))];
    let result = fixture.sessions.import_session(input()).await.unwrap();
    assert_eq!(result, imported(thread_id(), false));

    let failed = pair(
        "session_import_failed",
        "Could not create an Ortres thread for the ACP session.",
    );
    *fixture.world.shells.lock().unwrap() = vec![Ok(None)];
    assert_eq!(refused(&fixture).await, failed);
    fixture.world.launch_fails.store(false, Ordering::SeqCst);
    fixture.world.startup_fails.store(true, Ordering::SeqCst);
    assert_eq!(refused(&fixture).await, failed);

    *fixture.world.shells.lock().unwrap() = vec![Ok(None), Err("down")];
    assert_eq!(
        refused(&fixture).await,
        pair(
            "session_import_failed",
            "Could not inspect the imported ACP session after launch failed."
        )
    );
    assert_eq!(fixture.world.histories.lock().unwrap().len(), 0);
}
