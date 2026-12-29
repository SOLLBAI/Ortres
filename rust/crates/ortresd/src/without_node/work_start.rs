//! Starts what Node asks for once it is up: the scheduled tasks, the linked environments and the
//! workflows. Nobody else has their tables here.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, anyhow};
use ortres_protocol::Failure;
use serde_json::json;

use super::options::Options;
use super::settings::SettingsService;
use super::text;
use crate::orchestrator_runtime::run;
use crate::peer;
use crate::scheduled_tasks::host::SCHEDULED_TASKS;
use crate::workflows::host::{Activation, WORKFLOWS};
use crate::workflows::workflow_runtime::definitions_override;

fn started(what: &str, result: Result<(), Failure>) -> anyhow::Result<()> {
    result.map_err(|failure| anyhow!("{what} did not start: {failure:?}"))
}

/// After [`crate::serve`], which tells where the database is.
pub async fn start(
    options: &Options,
    prepared: &crate::Prepared,
    settings: &SettingsService,
) -> anyhow::Result<()> {
    let (tables, node) = (&prepared.tables, prepared.vcs.node());
    let state_dir = options.base_dir.join("userdata");
    // A managed policy keeps this mode from starting.
    let local = Arc::new(run::local_threads);
    let policy = json!({});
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
    started("the linked environments", links)?;

    let activation = Activation {
        target: workflows_dir(&options.base_dir),
        enabled: are_workflows_on(settings).await,
        ours: false,
    };
    let workflows = WORKFLOWS.activate(tables, Arc::clone(node), activation);
    started("the workflows", workflows.await)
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
