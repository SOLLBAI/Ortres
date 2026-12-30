//! The threads of a server without Node: the orchestrator as their only owner, over the providers
//! of this process (OrtresdOrchestration.ts).

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, anyhow, bail};
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use ortres_db::Database;
use ortres_shared::host_process;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

use super::provider_answers::Providers;
use super::session_instances::SessionInstance;
use super::{linked_thread_changes, native_events, needed, text};
use crate::node_calls::NodeCalls;
use crate::orchestrator_runtime::node_instances::KnownInstances;
use crate::orchestrator_runtime::run;
use crate::orchestrator_runtime::takeover_rpc::{self, Alone};
use crate::peer::remote_delegation;
use crate::provider::built_in_drivers::BuiltInDriverMembers;
use crate::provider::provider_orchestration_adapter_infrastructure::legacy_subagent_thread_ids;
use crate::watch_directory_replacements::AbortOnDrop;

pub struct Home<'a> {
    pub base_dir: &'a Path,
    pub cwd: &'a Path,
    pub migration_head: i64,
}

/// Takes the threads over, brings back those that a crash left running, and acts on them from then
/// on. The instances and the threads are followed for as long as what it returns lives.
pub async fn start(
    home: Home<'_>,
    node: &NodeCalls,
    providers: &Arc<Providers>,
    alone: Alone,
) -> anyhow::Result<Vec<AbortOnDrop>> {
    let missing = needed::missing(node);
    if !missing.is_empty() {
        bail!(
            "this version cannot run threads without Node: nothing here answers {}",
            missing.join(", ")
        );
    }
    let database = home.base_dir.join("userdata").join("statev2.sqlite");
    let server = server(&home, &database).await?;
    let following = follow_instances(Arc::clone(providers), run::INSTANCES.clone()).await;
    let taken = takeover_rpc::own_alone(&database, home.migration_head, server, alone);
    taken.await.map_err(|error| anyhow!(error))?;
    let threads = run::running().map_err(|error| anyhow!(error))?;
    let linked = linked_thread_changes::follow(&threads);
    let acting = threads.start_reactors().await;
    acting.map_err(|error| anyhow!("the threads run, but nothing acts on them: {error}"))?;
    let parts = crate::server_get_config::parts().await;
    let parts = parts.context("the server does not know itself")?;
    let own = parts.environment().await.context("no environment")?;
    let id = own["environmentId"].as_str().context("no environment id")?;
    let delegating = remote_delegation::start(&threads, id.to_owned());
    if delegating.is_none() {
        tracing::warn!("no tool can act on a linked environment: its links did not start");
    }
    Ok([following, linked].into_iter().chain(delegating).collect())
}

/// What Node says of its server in `internal.orchestration.begin`.
async fn server(home: &Home<'_>, database: &Path) -> anyhow::Result<Value> {
    let state_dir = home.base_dir.join("userdata");
    let (path, head) = (database.to_owned(), home.migration_head);
    let legacy = tokio::task::spawn_blocking(move || {
        let connection = Database::open(&path, head)?.into_connection();
        Ok::<_, anyhow::Error>(legacy_subagent_thread_ids(&connection)?)
    });
    // As Node starts without them.
    let legacy = legacy.await?.unwrap_or_else(|error| {
        tracing::warn!(%error, "the ids of older subagent threads are unavailable");
        HashSet::new()
    });
    Ok(json!({
        "agents": {
            "paths": {
                "cwd": text(home.cwd)?,
                "baseDir": text(home.base_dir)?,
                "stateDir": text(&state_dir)?,
                "providerStatusCacheDir": text(&home.base_dir.join("caches"))?,
                "attachmentsDir": text(&state_dir.join("attachments"))?,
            },
            "selfInvocation": { "command": host_process::executable_path() },
            "legacySubagentThreadIds": legacy,
            "nativeEvents": native_events::are_logged(),
        },
        "worktreesDir": text(&home.base_dir.join("worktrees"))?,
        "homeDirectory": host_process::home_directory(),
    }))
}

async fn wire_instance(entry: SessionInstance) -> Value {
    let binding = entry.credential_binding();
    let snapshot = (entry.instance.snapshot.get_snapshot)().await;
    let members = entry.instance.driver_members;
    let members = members.downcast_ref::<BuiltInDriverMembers>();
    let cursor = members.and_then(|members| members.sessions.cursor.as_ref());
    let launch = entry.launch;
    json!({
        "instanceId": launch.instance_id,
        "driver": entry.instance.driver_kind,
        "displayName": launch.display_name,
        "accentColor": launch.accent_color,
        "environment": launch.environment,
        "enabled": launch.enabled,
        "config": launch.config,
        "inferenceServerId": launch.inference_server_id,
        "continuationKey": entry.continuation_key,
        "credentialBinding": binding.map(|it| json!({ "owner": it.owner, "key": it.key })),
        "cursorCatalog": cursor.map(|cursor| (cursor.catalog)()),
        "snapshot": snapshot,
    })
}

/// Every instance as it is now.
async fn send(providers: &Providers, known: &KnownInstances, revision: u64) {
    let mut instances = Vec::new();
    for entry in providers.session_instances() {
        instances.push(wire_instance(entry).await);
    }
    let shown = providers.registry.get_providers().await;
    let sent = json!({ "revision": revision, "instances": instances, "providers": shown });
    // Never what was sent: it can hold secrets.
    if known.receive(sent).is_none() {
        tracing::error!("the threads did not get the changed provider instances");
    }
}

/// A value for each change of the status of an instance there is now.
fn status_changes(providers: &Providers) -> BoxStream<'static, ()> {
    let instances = providers.instances.list_instances().into_iter();
    let changes = instances.map(|it| (it.snapshot.stream_changes)().map(|_| ()).boxed());
    stream::select_all(changes).boxed()
}

/// Sends the instances once before it returns, then after each change of them or of their status.
async fn follow_instances(providers: Arc<Providers>, known: KnownInstances) -> AbortOnDrop {
    // Before the first send, so that no change falls between them.
    let changes = providers.instances.subscribe_changes();
    let shown = providers.registry.stream_changes().map(|_| ()).boxed();
    send(&providers, &known, 1).await;
    AbortOnDrop(tokio::spawn(keep_sending(providers, known, changes, shown)))
}

async fn keep_sending(
    providers: Arc<Providers>,
    known: KnownInstances,
    mut changes: broadcast::Receiver<()>,
    shown: BoxStream<'static, ()>,
) {
    let mut shown = shown.fuse();
    let mut statuses = status_changes(&providers).fuse();
    // Once more at first, for a status that changed before it was followed.
    for revision in 2.. {
        // Changes that came while one was sent are sent together. This also subscribes to the
        // statuses, so that no change falls between that and the send.
        while let Some(Some(())) = statuses.next().now_or_never() {}
        while let Some(Some(())) = shown.next().now_or_never() {}
        send(&providers, &known, revision).await;
        tokio::select! {
            changed = changes.recv() => match changed {
                Ok(()) | Err(RecvError::Lagged(_)) => {
                    statuses = status_changes(&providers).fuse();
                }
                Err(RecvError::Closed) => return,
            },
            Some(()) = statuses.next() => {}
            Some(()) = shown.next() => {}
        }
    }
}

#[cfg(test)]
#[path = "threads_tests.rs"]
mod tests;
