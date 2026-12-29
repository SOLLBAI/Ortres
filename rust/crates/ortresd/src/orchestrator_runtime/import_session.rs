//! `server.importAcpRegistrySession` while ortresd runs the threads: `importSession` of
//! `apps/server/src/provider/AcpRegistrySessions.ts` over the running threads. Node keeps the
//! instances and the permit that holds a deletion off, so without the permit the request goes on
//! to Node, where there is one.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::event_sink::write_effect::WriteCause;
use ortres_orchestration::thread_launch_service::ThreadLaunchInput;
use ortres_protocol::{Failure, Router};
use serde_json::{Value, json};

use super::node_instances::KnownInstances;
use super::run::{self, RunningThreads};
use crate::acp_registry_catalog::NodeLease;
use crate::acp_registry_management::{
    DELETE_TAGS, failure, no_turn, read_session_id, to_its_end, trimmed,
};
use crate::methods::{HandBack, hand_back_because, require_scope};
use crate::node_calls::NodeCalls;
use crate::owned_tables::now_millis;
use crate::project::agent_session_importer::inputs::ImportProjects;
use crate::project::agent_session_importer::{BoxError, NativeHistoryImporter};
use crate::project::project_service::ProjectService;
use crate::provider::acp_registry_sessions::{
    AcpRegistryImportSessionInput, AcpRegistrySessions, SessionInstance, SessionInstances,
    SessionLaunches,
};
use crate::provider::provider_auth_rpc::read_instance;
use crate::rpc_scopes::required_scope;

pub const IMPORT: &str = "server.importAcpRegistrySession";

/// The one driver whose instances have `acpSessionManagement`.
const ACP_DRIVER: &str = "acpRegistry";

/// An optional key that can be `null`. The outer `None` is a value that Node refuses or rewrites.
#[allow(clippy::option_option)]
fn nullable(payload: &Value, key: &str, max: usize) -> Option<Option<Option<String>>> {
    match payload.get(key) {
        None => Some(None),
        Some(Value::Null) => Some(Some(None)),
        text => trimmed(text, max).map(|text| Some(Some(text))),
    }
}

/// `None` for what Node's schema refuses, and for text that it trims: Node answers those.
fn read(payload: &Value) -> Option<AcpRegistryImportSessionInput> {
    let instance_id = read_instance(payload)?;
    (payload["instanceId"] == instance_id).then_some(())?;
    Some(AcpRegistryImportSessionInput {
        instance_id,
        project_id: trimmed(payload.get("projectId"), usize::MAX)?,
        session_id: read_session_id(payload)?,
        title: nullable(payload, "title", 1_024)?,
        updated_at: nullable(payload, "updatedAt", 128)?,
    })
}

/// Asked for each request: Node can leave the threads to ortresd while a client is connected.
pub fn is_here(payload: &Value) -> bool {
    run::running().is_ok() && read(payload).is_some()
}

impl ImportProjects for ProjectService {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, BoxError>> {
        async move {
            let project = Self::get_by_id(self, project_id, false).await?;
            Ok(project.map(serde_json::to_value).transpose()?)
        }
        .boxed()
    }
}

impl SessionInstances for KnownInstances {
    fn get_instance(&self, instance_id: &str) -> Option<SessionInstance> {
        let driver_kind = self.driver(instance_id)?;
        Some(SessionInstance {
            has_session_management: driver_kind == ACP_DRIVER,
            driver_kind,
            snapshot: self.status(instance_id)?,
        })
    }

    fn get_providers(&self) -> Vec<Value> {
        self.providers()
    }
}

impl SessionLaunches for RunningThreads {
    fn launch<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, Result<(), WriteCause>> {
        async move {
            let input = ThreadLaunchInput::read(input).ok_or("Invalid launch input.")?;
            self.launches.launches.launch(input).await?;
            Ok(())
        }
        .boxed()
    }
}

fn sessions(threads: &Arc<RunningThreads>) -> AcpRegistrySessions {
    let (runtime, stores) = (&threads.runtime, &threads.runtime.stores);
    AcpRegistrySessions {
        projects: Arc::clone(&threads.projects) as _,
        instances: Arc::new(run::INSTANCES.clone()),
        thread_management: Arc::new(Arc::clone(&runtime.orchestrator)),
        thread_launch: Arc::clone(threads) as _,
        agent_session_importer: Arc::new(NativeHistoryImporter {
            threads: Arc::new(Arc::clone(&runtime.orchestrator)),
            event_sink: Arc::clone(&stores.event_sink) as _,
            registry: Arc::clone(&threads.provider_adapters),
            thread_commands: Arc::clone(&stores.thread_commands),
            now: Arc::new(now_millis),
        }),
        sql: stores.sql.clone(),
    }
}

/// Imports under Node's session mutation permit. Before it is held nothing was written, so the
/// request can still go to Node, which waits for the permit as long as it takes.
async fn import(
    sessions: AcpRegistrySessions,
    node: Arc<NodeCalls>,
    input: AcpRegistryImportSessionInput,
) -> Result<Value, Failure> {
    let lease = NodeLease::acquire(&node, &DELETE_TAGS, json!({}))
        .await
        .ok_or_else(|| no_turn(&node, "session_import_failed"))?;
    let imported = sessions.import_session(input).await;
    lease.release().await;
    let imported = imported.map_err(|error| failure(&error))?;
    Ok(json!({ "threadId": imported.thread_id, "imported": imported.imported }))
}

pub fn routes(router: Router, scopes: &Arc<Vec<String>>, node: &Arc<NodeCalls>) -> Router {
    let (scopes, node) = (Arc::clone(scopes), Arc::clone(node));
    router.unary(IMPORT, move |payload, _| {
        let (scopes, node) = (Arc::clone(&scopes), Arc::clone(&node));
        async move {
            let gate = || hand_back_because(HandBack::Gate);
            require_scope(&scopes, required_scope(IMPORT).ok_or_else(gate)?)?;
            let input = read(&payload).ok_or_else(gate)?;
            let threads = run::running().map_err(|_| gate())?;
            // A client that leaves must not cut off a thread between its launch and its history.
            to_its_end(import(sessions(&threads), node, input)).await
        }
        .boxed()
    })
}

#[cfg(test)]
#[path = "import_session_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
