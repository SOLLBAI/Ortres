//! Starts what Node asks for once it is up: the scheduled tasks with their webhooks, the linked
//! environments and, over the threads, the workflows and the storage cleanup. Nobody else has their
//! tables here.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, anyhow};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_protocol::Failure;
use serde_json::json;

use super::options::Options;
use super::settings::SettingsService;
use super::text;
use super::work_history_homes::HistorySettings;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::orchestrator_runtime::run;
use crate::owned_tables::now_millis;
use crate::peer;
use crate::project::agent_session_routes;
use crate::scheduled_tasks::host::SCHEDULED_TASKS;
use crate::scheduled_tasks::scheduled_task_service::ScheduledTaskError;
use crate::scheduled_tasks::webhook_route::WebhookRoute;
use crate::storage_cleanup::live as storage_cleanup;
use crate::workflows::host::{Activation, WORKFLOWS};
use crate::workflows::workflow_runtime::definitions_override;
use crate::workflows::workflows::{WorkflowError, WorkflowsService as _};

fn started(what: &str, result: Result<(), Failure>) -> anyhow::Result<()> {
    result.map_err(|failure| anyhow!("{what} did not start: {failure:?}"))
}

/// After [`crate::serve`], which tells where the database is.
pub async fn start(
    options: &Options,
    prepared: &crate::Prepared,
    settings: &SettingsService,
) -> anyhow::Result<()> {
    agent_session_routes::find_homes_in(Arc::new(HistorySettings(settings.clone())));
    let (tables, node) = (&prepared.tables, prepared.vcs.node());
    let state_dir = options.base_dir.join("userdata");
    let local = Arc::new(run::local_threads);
    let managed = settings.managed_policy();
    let policy = managed.as_ref().map_or_else(
        || json!({}),
        |policy| json!({ "document": policy.document, "summary": policy.summary }),
    );
    let tasks = SCHEDULED_TASKS.activate(tables, Arc::clone(node), local, &policy);
    started("the scheduled tasks", tasks.await)?;

    let parts = crate::server_get_config::parts().await;
    let parts = parts.context("the server does not know itself")?;
    let own = parts.environment().await.context("no environment")?;
    let links = json!({
        "environmentId": own["environmentId"],
        "label": own["label"],
        "secretsDir": text(&state_dir.join("secrets"))?,
        "settingsPath": text(&state_dir.join("settings.json"))?,
        "managedPolicy": false,
    });
    let links = peer::rpc::activate(tables, node, &links).await;
    started("the linked environments", links)
}

/// Once the threads run, which workflow runs start and a sweep reads. Nothing is swept before
/// `activated`, and no sweep is asked for once what this returns is dropped.
pub async fn start_over_threads(
    options: &Options,
    prepared: &crate::Prepared,
    settings: &SettingsService,
    activated: BoxFuture<'static, ()>,
) -> anyhow::Result<Option<storage_cleanup::Started>> {
    let activation = Activation {
        target: workflows_dir(&options.base_dir),
        enabled: are_workflows_on(settings).await,
        ours: true,
    };
    let node = Arc::clone(prepared.vcs.node());
    let workflows = WORKFLOWS.activate(&prepared.tables, node, activation);
    started("the workflows", workflows.await)?;

    let changed = super::told(settings.changes());
    let cleaning = storage_cleanup::start(&prepared.vcs, &prepared.tables, activated, changed);
    let cleaning = cleaning.await.inspect_err(|error| {
        tracing::warn!(%error, "storage cleanup did not start");
    });
    Ok(cleaning.ok())
}

/// The webhooks. It answers from the first request on: with 503 until the tasks can run.
pub fn webhook_route(secrets_dir: &Path) -> anyhow::Result<WebhookRoute> {
    Ok(WebhookRoute {
        secrets: Arc::new(ServerSecretStore::open(secrets_dir)?),
        environment_id: Arc::new(|| {
            async {
                let parts = crate::server_get_config::parts().await?;
                let own = parts.environment().await?;
                own["environmentId"].as_str().map(str::to_owned)
            }
            .boxed()
        }),
        trigger: Arc::new(|request| {
            async move {
                let hosted = SCHEDULED_TASKS.get()?;
                let delivered =
                    hosted.run(async move |service| service.trigger_webhook(request).await);
                Some(delivered.await.unwrap_or_else(|_| {
                    Err(ScheduledTaskError::new("The scheduled tasks stopped."))
                }))
            }
            .boxed()
        }),
        workflow: Arc::new(|delivery| {
            async move {
                let hosted = WORKFLOWS.get()?;
                let delivered = hosted.run(async move |gate| gate.deliver(delivery).await);
                Some(
                    delivered.await.unwrap_or_else(|failure| {
                        Err(WorkflowError::Broke(format!("{failure:?}")))
                    }),
                )
            }
            .boxed()
        }),
        now: Arc::new(now_millis),
    })
}

fn workflows_dir(base_dir: &Path) -> PathBuf {
    definitions_override().unwrap_or_else(|| base_dir.join("workflows"))
}

async fn are_workflows_on(settings: &SettingsService) -> bool {
    let settings = settings.get().await;
    settings.is_ok_and(|settings| settings["workflowsEnabled"] == true)
}

/// Turns the workflows as the setting says, for as long as the settings are there.
pub async fn follow(settings: SettingsService) {
    let mut changes = settings.changes();
    loop {
        let enabled = are_workflows_on(&settings).await;
        if let Some(hosted) = WORKFLOWS.get()
            && let Err(failure) = hosted.run(async move |gate| gate.turn(enabled).await).await
        {
            tracing::warn!(
                ?failure,
                "The workflows were not turned as the settings say"
            );
        }
        if changes.changed().await.is_err() {
            return std::future::pending().await;
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "work_start_tests.rs"]
mod tests;
