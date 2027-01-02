//! `agentSessions.scan` and `agentSessions.import`. While history import is off nothing is read,
//! and both are answered whoever runs the threads. With it on, the import writes threads and reads
//! what the scan found, so both are answered here only while ortresd runs the threads.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use futures::FutureExt as _;
use ortres_protocol::{Failure, Router};
use ortres_shared::host_process;
use ortres_store::project_store::get_project_shell;
use serde_json::{Value, json};

use super::agent_session_import_rpc::{
    import_agent_sessions, import_nothing, read_input, scan_failure,
};
use super::agent_session_importer::AgentSessionImporter;
use super::agent_session_scanner::SessionScanner;
use super::agent_session_scanner::files::{Folders, ScannerFolders, temporary_directory};
use super::project_service::ServerSettingsService;
use crate::agent_sessions::{self, SettingsSource};
use crate::db::Store;
use crate::methods::{Deferred, hand_back_because, require_scope};
use crate::node_calls::NodeCalls;
use crate::orchestrator_host_ports::settings::NodeSettings;
use crate::orchestrator_runtime::run::{self, RunningThreads};
use crate::owned_tables::now_millis;
use crate::rpc_scopes::required_scope;
use crate::source_control::source_control_definitions::source_control_definitions;

pub const SCAN: &str = "agentSessions.scan";
pub const IMPORT: &str = "agentSessions.import";

pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    match tag {
        SCAN => payload.is_object(),
        IMPORT => read_input(payload).is_some(),
        _ => false,
    }
}

/// The scanner of the running threads, which keeps what its last scan found.
static SCANNER: OnceLock<SessionScanner> = OnceLock::new();
/// Only of a server without Node. Node keeps the secrets in its own.
static OWN_SETTINGS: OnceLock<Arc<dyn ServerSettingsService>> = OnceLock::new();

/// Has the scan find the homes in `settings`, before the first of them.
pub fn find_homes_in(settings: Arc<dyn ServerSettingsService>) {
    // Only one server runs in a process.
    let _ = OWN_SETTINGS.set(settings);
}

#[derive(Clone)]
struct Sessions {
    settings: Arc<SettingsSource>,
    db: Arc<Store>,
    node: Arc<NodeCalls>,
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Failure> {
    let done = tokio::task::spawn_blocking(work).await;
    done.map_err(|join| Failure::Die(json!(join.to_string())))
}

impl Sessions {
    fn new_scanner(&self, threads: &RunningThreads) -> Result<SessionScanner, Failure> {
        let unsupported = || hand_back_because(Deferred::Unsupported);
        // `settings.json` is in the state directory, which is in the base directory.
        let base_dir = self.settings.path.ancestors().nth(2);
        let base_dir = base_dir.and_then(Path::to_str).ok_or_else(unsupported)?;
        let definitions = source_control_definitions().map_err(|_| unsupported())?;
        let folders = ScannerFolders {
            home: host_process::home_directory(),
            base_dir: base_dir.to_owned(),
            worktrees_dir: format!("{base_dir}/worktrees"),
            temporary: temporary_directory(),
        };
        let settings = OWN_SETTINGS.get().cloned();
        Ok(SessionScanner::new(
            settings.unwrap_or_else(|| Arc::new(NodeSettings(Arc::clone(&self.node)))),
            threads.runtime.stores.sql.clone(),
            Folders::new(folders, Arc::new(definitions), Arc::new(now_millis)),
        ))
    }

    /// The scanner, and the threads it finds sessions for. Node keeps both while it runs them.
    async fn running(&self) -> Result<(Arc<RunningThreads>, SessionScanner), Failure> {
        let threads = run::running().map_err(|_| hand_back_because(Deferred::Gate))?;
        let scanner = if let Some(scanner) = SCANNER.get() {
            scanner.clone()
        } else {
            let scanner = self.new_scanner(&threads)?;
            SCANNER.get_or_init(|| scanner).clone()
        };
        let finds = scanner.finds_every_home().await;
        if !finds.map_err(|error| scan_failure(&error))? {
            return Err(hand_back_because(Deferred::Unsupported));
        }
        Ok((threads, scanner))
    }

    async fn scan(self) -> Result<Value, Failure> {
        let settings = Arc::clone(&self.settings);
        #[allow(clippy::cast_precision_loss)]
        let nothing = blocking(move || agent_sessions::scan(&settings, now_millis() as f64));
        if let Some(nothing) = nothing.await? {
            return Ok(nothing);
        }
        let (_, scanner) = self.running().await?;
        let found = scanner.scan().await.map_err(|error| scan_failure(&error))?;
        found.ok_or_else(|| hand_back_because(Deferred::Unsupported))
    }

    async fn import(self, payload: Value) -> Result<Value, Failure> {
        let input = read_input(&payload).ok_or_else(|| hand_back_because(Deferred::Gate))?;
        let settings = Arc::clone(&self.settings);
        if blocking(move || agent_sessions::is_import_off(&settings)).await? {
            let db = Arc::clone(&self.db);
            let project_id = input.project_id.clone();
            let read =
                move || db.read(|connection| get_project_shell(connection, &project_id).ok());
            let project = blocking(read).await?;
            let project = project.ok_or_else(|| hand_back_because(Deferred::Db))?;
            return import_nothing(project.as_ref(), &input);
        }
        let (threads, scanner) = self.running().await?;
        let stores = &threads.runtime.stores;
        let importer = AgentSessionImporter {
            scanner: Arc::new(scanner),
            threads: Arc::new(Arc::clone(&threads.runtime.orchestrator)),
            projects: Arc::clone(&threads.projects) as _,
            event_sink: Arc::clone(&stores.event_sink) as _,
            sql: stores.sql.clone(),
            settings: Arc::new(NodeSettings(Arc::clone(&self.node))),
            // Node keeps the threads under a policy (OrtresdOrchestration.ts).
            ceiling: None,
        };
        import_agent_sessions(&importer, &input).await
    }
}

pub fn routes(
    router: Router,
    scopes: &Arc<Vec<String>>,
    settings: &Arc<SettingsSource>,
    db: &Arc<Store>,
    node: &Arc<NodeCalls>,
) -> Router {
    let sessions = Sessions {
        settings: Arc::clone(settings),
        db: Arc::clone(db),
        node: Arc::clone(node),
    };
    [SCAN, IMPORT].into_iter().fold(router, |router, tag| {
        let (scopes, sessions) = (Arc::clone(scopes), sessions.clone());
        router.unary(tag, move |payload, _| {
            let (scopes, sessions) = (Arc::clone(&scopes), sessions.clone());
            async move {
                let scope = required_scope(tag);
                require_scope(
                    &scopes,
                    scope.ok_or_else(|| hand_back_because(Deferred::Gate))?,
                )?;
                match tag {
                    SCAN => sessions.scan().await,
                    _ => sessions.import(payload).await,
                }
            }
            .boxed()
        })
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::project::project_service::test_fixture::database;

    const HEAD: i64 = 999_999;

    /// The projects of `agentSessions.import/node.ndjson`, on a host that runs no threads.
    fn sessions(directory: &Path, settings: &str) -> Sessions {
        let path = directory.join("userdata").join("settings.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, settings).unwrap();
        let state = directory.join("statev2.sqlite");
        let connection = database();
        connection
            .execute_batch(&format!(
                "CREATE TABLE IF NOT EXISTS effect_sql_migrations
                       (migration_id INTEGER PRIMARY KEY NOT NULL, name TEXT NOT NULL);
                     INSERT INTO effect_sql_migrations (migration_id, name) VALUES ({HEAD}, 'head');
                     INSERT INTO projection_projects
                       (project_id, title, workspace_root, scripts_json, created_at, updated_at)
                     VALUES
                       ('p-import', 'P', '<root>/repos/import', '[]', '2026-01-01', '2026-01-01'),
                       ('p-none', 'P', '<root>/repos/empty', '[]', '2026-01-01', '2026-01-01');"
            ))
            .unwrap();
        connection
            .execute("VACUUM INTO ?1", [state.to_str().unwrap()])
            .unwrap();
        Sessions {
            settings: Arc::new(SettingsSource {
                path,
                managed_policy: false,
            }),
            db: Arc::new(Store::new(state, HEAD)),
            node: Arc::new(NodeCalls::default()),
        }
    }

    #[tokio::test]
    async fn answers_an_import_as_node_does_while_import_is_off() {
        let directory = tempfile::tempdir().unwrap();
        let sessions = sessions(directory.path(), "{}");
        let recorded = include_str!("../../../../fixtures/golden/agentSessions.import/node.ndjson");
        for line in recorded.lines() {
            let case: Value = serde_json::from_str(line).unwrap();
            let exit = &case["exit"];
            let expected = match exit.get("err") {
                Some(cause) => Err(Failure::Fail(cause["reasons"][0]["error"].clone())),
                // Recorded with import on; off, no session is found.
                None => Ok(json!({ "importedCount": 0, "skippedCount": 0 })),
            };
            let answer = sessions.clone().import(case["payload"].clone()).await;
            assert_eq!(answer, expected, "{line}");
        }
        let nothing = sessions.scan().await.unwrap();
        assert_eq!(nothing["candidates"], json!([]));
    }

    /// The import would write threads, and what it reads comes from the scan.
    #[tokio::test]
    async fn leaves_both_to_node_while_node_runs_the_threads() {
        let directory = tempfile::tempdir().unwrap();
        let on = sessions(directory.path(), r#"{"enableAgentHistoryImport":true}"#);
        let gate = || Err(hand_back_because(Deferred::Gate));
        assert_eq!(on.clone().scan().await, gate());
        assert_eq!(on.import(json!({ "projectId": "p-none" })).await, gate());
    }

    #[tokio::test]
    async fn leaves_an_import_to_node_without_the_database() {
        let directory = tempfile::tempdir().unwrap();
        let mut off = sessions(directory.path(), "{}");
        off.db = Arc::new(Store::new(directory.path().join("no.sqlite"), HEAD));
        assert_eq!(
            off.import(json!({ "projectId": "p-none" })).await,
            Err(hand_back_because(Deferred::Db))
        );
    }
}
