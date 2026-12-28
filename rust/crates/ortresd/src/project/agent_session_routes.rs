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
use crate::agent_sessions::{self, SettingsSource};
use crate::db::Store;
use crate::methods::{HandBack, hand_back_because, require_scope};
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
        let unsupported = || hand_back_because(HandBack::Unsupported);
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
        Ok(SessionScanner::new(
            Arc::new(NodeSettings(Arc::clone(&self.node))),
            threads.runtime.stores.sql.clone(),
            Folders::new(folders, Arc::new(definitions), Arc::new(now_millis)),
        ))
    }

    /// The scanner, and the threads it finds sessions for. Node keeps both while it runs them.
    async fn running(&self) -> Result<(Arc<RunningThreads>, SessionScanner), Failure> {
        let threads = run::running().map_err(|_| hand_back_because(HandBack::Gate))?;
        let scanner = if let Some(scanner) = SCANNER.get() {
            scanner.clone()
        } else {
            let scanner = self.new_scanner(&threads)?;
            SCANNER.get_or_init(|| scanner).clone()
        };
        let finds = scanner.finds_every_home().await;
        if !finds.map_err(|error| scan_failure(&error))? {
            return Err(hand_back_because(HandBack::Unsupported));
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
        found.ok_or_else(|| hand_back_because(HandBack::Unsupported))
    }

    async fn import(self, payload: Value) -> Result<Value, Failure> {
        let input = read_input(&payload).ok_or_else(|| hand_back_because(HandBack::Gate))?;
        let settings = Arc::clone(&self.settings);
        if blocking(move || agent_sessions::is_import_off(&settings)).await? {
            let db = Arc::clone(&self.db);
            let project_id = input.project_id.clone();
            let read =
                move || db.read(|connection| get_project_shell(connection, &project_id).ok());
            let project = blocking(read).await?;
            let project = project.ok_or_else(|| hand_back_because(HandBack::Db))?;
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
                    scope.ok_or_else(|| hand_back_because(HandBack::Gate))?,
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
