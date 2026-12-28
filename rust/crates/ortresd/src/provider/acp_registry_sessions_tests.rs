#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::FutureExt as _;
use ortres_orchestration::thread_launch_service::{ThreadLaunchError, ThreadLaunchOperation};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use pretty_assertions::assert_eq;
use rusqlite::Connection;

use super::*;
use crate::project::agent_session_importer::BoxError;

const DRIVER: &str = "acpRegistry";

/// What the services answer and what they were asked.
pub(crate) struct World {
    project: Mutex<Result<Option<Value>, &'static str>>,
    instance: AtomicBool,
    manages_sessions: AtomicBool,
    snapshot: Mutex<Value>,
    providers: Mutex<Vec<Value>>,
    /// One answer per read, in order; the last one stays.
    shells: Mutex<Vec<Result<Option<Value>, &'static str>>>,
    launch_fails: AtomicBool,
    history_fails: AtomicBool,
    pub(crate) launches: Mutex<Vec<Value>>,
    histories: Mutex<Vec<(String, String)>>,
}

impl Default for World {
    fn default() -> Self {
        Self {
            project: Mutex::new(Ok(Some(json!({ "workspaceRoot": "/work" })))),
            instance: AtomicBool::new(true),
            manages_sessions: AtomicBool::new(true),
            providers: Mutex::new(vec![json!({
                "instanceId": "acp",
                "models": [{ "slug": "first" }, { "slug": "chosen", "isDefault": true }],
            })]),
            snapshot: Mutex::new(json!({ "nativeSessions": { "canLoad": true } })),
            shells: Mutex::new(vec![Ok(None)]),
            launch_fails: AtomicBool::new(false),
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

impl SessionInstances for Services {
    fn get_instance(&self, _: &str) -> Option<SessionInstance> {
        let found = self.0.instance.load(Ordering::SeqCst);
        found.then(|| SessionInstance {
            driver_kind: DRIVER.to_owned(),
            has_session_management: self.0.manages_sessions.load(Ordering::SeqCst),
            snapshot: self.0.snapshot.lock().unwrap().clone(),
        })
    }

    fn get_providers(&self) -> Vec<Value> {
        self.0.providers.lock().unwrap().clone()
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

impl SessionLaunches for Services {
    fn launch<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, Result<(), WriteCause>> {
        self.0.launches.lock().unwrap().push(input.clone());
        let failed = self.0.launch_fails.load(Ordering::SeqCst);
        async move {
            if !failed {
                return Ok(());
            }
            Err(ThreadLaunchFailure::Launch(ThreadLaunchError {
                operation: ThreadLaunchOperation::CreateThread,
                command_id: "c".to_owned(),
                project_id: "project".to_owned(),
                thread_id: None,
                cause: "disabled".into(),
            })
            .into())
        }
        .boxed()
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
                return Err(NativeHistoryError::Adapter(Box::new(unreadable())).into());
            }
            Ok(())
        }
        .boxed()
    }
}

/// What the recorded agent answers to session/load.
fn unreadable() -> ProviderAdapterV2Error {
    let message = "No history";
    ProviderAdapterV2Error::ReadThreadSnapshot {
        driver: DRIVER.to_owned(),
        provider_thread_id: "provider-thread".to_owned(),
        cause: Some(Box::new(json!({
            "_tag": "AcpRequestError", "message": message, "errorMessage": message,
            "code": -32603, "method": "session/load", "operation": "receive-response",
            "cause": message,
        }))),
    }
}

pub(crate) struct Fixture {
    pub(crate) world: Arc<World>,
    pub(crate) sessions: AcpRegistrySessions,
}

pub(crate) fn fixture() -> Fixture {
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
    let sessions = AcpRegistrySessions {
        projects: services(),
        instances: services(),
        thread_management: services(),
        thread_launch: services(),
        agent_session_importer: services(),
        sql: SqlClient::new(connection),
    };
    Fixture { world, sessions }
}

pub(crate) fn input() -> AcpRegistryImportSessionInput {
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
    let fixture = fixture();
    fixture
        .world
        .manages_sessions
        .store(false, Ordering::SeqCst);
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
    let fixture = fixture();
    fixture.world.providers.lock().unwrap().clear();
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

/// The recorded answer of rust/fixtures/golden/server.importAcpRegistrySession.
#[tokio::test]
async fn tells_what_the_import_stopped_at_as_node_does() {
    let recorded =
        include_str!("../../../../fixtures/golden/server.importAcpRegistrySession/node.ndjson");
    let recorded = recorded
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|answer| answer["name"] == "history.stillUnreadable")
        .unwrap();
    let mut node = recorded["exit"]["err"][0]["error"].clone();
    node["cause"]["message"] =
        json!("Failed to read acpRegistry provider thread snapshot provider-thread.");

    let fixture = fixture();
    *fixture.world.shells.lock().unwrap() = vec![Ok(Some(json!({ "latestRunId": null })))];
    fixture.world.history_fails.store(true, Ordering::SeqCst);
    let error = fixture.sessions.import_session(input()).await.unwrap_err();
    assert_eq!(serde_json::to_value(error).unwrap(), node);

    *fixture.world.shells.lock().unwrap() = vec![Ok(None)];
    fixture.world.launch_fails.store(true, Ordering::SeqCst);
    let error = fixture.sessions.import_session(input()).await.unwrap_err();
    assert_eq!(
        error.cause.unwrap(),
        json!({
            "name": "ThreadLaunchError",
            "message": "Thread launch c failed during create-thread.",
            "cause": { "name": "Error", "message": "disabled" },
        })
    );
}
