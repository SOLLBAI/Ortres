//! What `apps/server/src/serverRuntimeStartup.ts` does once the threads run: it tells the clients
//! that the server is up, that older threads are still being brought over, and updates the
//! projects that ask for it.

use std::collections::BTreeSet;
use std::sync::Arc;

use anyhow::Context as _;
use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use ortres_orchestration::thread_launch_service::{ThreadLaunchFailure, ThreadLaunchInput};
use ortres_shared::project_settings::resolve_project_settings;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::active_shell_index::ShellIndexEntry;
use serde_json::{Value, json};

use super::options::Options;
use super::settings::SettingsService;
use super::text;
use crate::external_launcher::build_file_manager_reveal_power_shell_source::live;
use crate::orchestrator_runtime::run::{RunningThreads, running};
use crate::owned_tables::{OwnedTables, now_iso};
use crate::project::project_service::{
    ProjectBootstrapInput, ProjectBootstrapResult, ProjectServiceError,
};
use crate::project_shells::list_shells;
use crate::server_lifecycle_events::ServerLifecycleEvents;
use crate::server_runtime_startup::{
    AutoBootstrapInputs, AutoBootstrapWelcomeTargets, StartupCause,
    resolve_auto_bootstrap_welcome_targets,
};
use crate::vcs_branch::VcsState;
use crate::vcs_status::owner::refresh_status;
use crate::watch_directory_replacements::AbortOnDrop;

/// `autoPullProjects`.
const PULLS_AT_ONCE: usize = 4;

fn welcome(environment: &Value, cwd: &str, targets: AutoBootstrapWelcomeTargets) -> Value {
    let mut folders = cwd.rsplit(['/', '\\']).filter(|name| !name.is_empty());
    let project_name = folders.next().unwrap_or("project");
    let mut payload =
        json!({ "environment": environment, "cwd": cwd, "projectName": project_name });
    if let Some(id) = targets.bootstrap_project_id {
        payload["bootstrapProjectId"] = json!(id);
    }
    if let Some(id) = targets.bootstrap_thread_id {
        payload["bootstrapThreadId"] = json!(id);
    }
    json!({ "version": 1, "type": "welcome", "payload": payload })
}

struct Bootstrap<'a> {
    threads: &'a RunningThreads,
    settings: &'a SettingsService,
}

impl AutoBootstrapInputs for Bootstrap<'_> {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, StartupCause>> {
        async move {
            let settings = self.settings.get().await;
            let settings = settings.map_err(|error| error.to_string())?;
            Ok(settings
                .as_object()
                .ok_or("the settings are no object")?
                .clone())
        }
        .boxed()
    }

    fn bootstrap(
        &self,
        input: ProjectBootstrapInput,
    ) -> BoxFuture<'_, Result<ProjectBootstrapResult, ProjectServiceError>> {
        self.threads.projects.bootstrap(input).boxed()
    }

    fn list_active_shell_index(&self) -> BoxFuture<'_, Result<Vec<ShellIndexEntry>, StartupCause>> {
        async move {
            let threads = self.threads.runtime.threads.management();
            let listed = threads.list_active_shell_index().await;
            listed.map_err(|error| error.to_string().into())
        }
        .boxed()
    }

    fn launch(
        &self,
        input: ThreadLaunchInput,
    ) -> BoxFuture<'_, Result<String, ThreadLaunchFailure>> {
        async move {
            let launched = self.threads.launches.launches.launch(input).await;
            launched.map(|launched| launched.thread_id)
        }
        .boxed()
    }
}

/// The project and the thread that a client opens first, made where the folder has none.
async fn open_folder(
    cwd: &str,
    threads: &RunningThreads,
    settings: &SettingsService,
) -> AutoBootstrapWelcomeTargets {
    let inputs = Bootstrap { threads, settings };
    let targets = Box::pin(resolve_auto_bootstrap_welcome_targets(cwd, &inputs));
    targets.await.unwrap_or_else(|error| {
        tracing::warn!(%error, "the working folder was not made a project");
        AutoBootstrapWelcomeTargets::default()
    })
}

/// Call it once sign-in is open: a client takes `ready` for a server that answers it.
pub async fn tell(
    options: &Options,
    settings: &SettingsService,
    lifecycle: &ServerLifecycleEvents,
    update_outcome: Option<Value>,
) -> anyhow::Result<()> {
    let cwd = text(&options.cwd)?;
    let targets = match running() {
        Ok(threads) if options.bootstraps_project => open_folder(cwd, &threads, settings).await,
        _ => AutoBootstrapWelcomeTargets::default(),
    };
    let parts = crate::server_get_config::parts().await;
    let parts = parts.context("the server does not know itself")?;
    let own = parts.environment().await.context("no environment")?;
    lifecycle.publish(welcome(&own, cwd, targets));
    lifecycle.publish(ready(&own, update_outcome));
    Ok(())
}

fn ready(environment: &Value, update_outcome: Option<Value>) -> Value {
    let mut payload = json!({ "at": now_iso(), "environment": environment });
    if let Some(outcome) = update_outcome {
        payload["updateOutcome"] = outcome;
    }
    json!({ "version": 1, "type": "ready", "payload": payload })
}

pub async fn open_browser(pairing_link: &str) {
    let opened = live().launch_browser(pairing_link).await;
    // The error holds the command line, and with it the link, which is a credential.
    if opened.is_err() {
        println!("No browser could be opened. Open the pairing URL above in yours.");
    }
}

/// The clients show that older threads are on their way until all of them are here.
pub fn tell_of_older_threads(
    threads: &RunningThreads,
    lifecycle: &ServerLifecycleEvents,
) -> AbortOnDrop {
    let importer = Arc::clone(&threads.runtime.stores.legacy_importer);
    let lifecycle = lifecycle.clone();
    AbortOnDrop(tokio::spawn(async move {
        let count = match importer.pending_thread_count().await {
            Ok(count) if count > 0 => count,
            Ok(_) => return,
            Err(error) => {
                tracing::warn!(cause = ?error.cause, "the older threads could not be counted");
                return;
            }
        };
        let tell = |status: &str| {
            lifecycle.publish(json!({
                "version": 1,
                "type": "legacyThreadMigration",
                "payload": { "status": status, "totalThreadCount": count },
            }));
        };
        tell("running");
        // The threads began this at their start. A second call waits for each that is on its way.
        importer.import_pending_transcripts().await;
        tell("complete");
    }))
}

/// The folders of the projects that are to follow their remote, each once.
fn folders_to_pull(projects: &[Value], settings: &Value) -> BTreeSet<String> {
    let Some(settings) = settings.as_object() else {
        return BTreeSet::new();
    };
    let pulls = |project: &&Value| {
        let resolved = resolve_project_settings(settings, project["id"].as_str(), None, None);
        resolved.settings.get("defaultAutoPull") == Some(&Value::Bool(true))
    };
    let folders = projects.iter().filter(pulls);
    folders
        .filter_map(|project| project["workspaceRoot"].as_str().map(str::to_owned))
        .collect()
}

/// Reads the status of these projects as if somebody looked at them, which fetches and then pulls
/// what can be pulled.
pub fn pull_projects(
    settings: SettingsService,
    tables: Arc<OwnedTables>,
    vcs: Arc<VcsState>,
) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        let projects = match tables.reader().await {
            Some(reader) => {
                reader
                    .read(|connection| list_shells(connection, None))
                    .await
            }
            None => None,
        };
        let (Some(projects), Ok(settings)) = (projects, settings.get().await) else {
            tracing::warn!("Failed to load projects for automatic pull");
            return;
        };
        futures::stream::iter(folders_to_pull(&projects, &settings))
            .for_each_concurrent(PULLS_AT_ONCE, |cwd| {
                let vcs = &vcs;
                async move {
                    if refresh_status(vcs, cwd.clone(), false).await.is_err() {
                        tracing::warn!(cwd, "Automatic project pull failed");
                    }
                }
            })
            .await;
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn ready_says_how_an_update_ended() {
        let outcome = json!({ "id": "one", "status": "committed" });
        let told = ready(&json!({}), Some(outcome.clone()));
        assert_eq!(told["payload"]["updateOutcome"], outcome);
        let plain = ready(&json!({}), None);
        let payload = plain["payload"].as_object().unwrap();
        assert!(!payload.contains_key("updateOutcome"));
    }

    #[test]
    fn names_the_folder_it_serves() {
        let cases = [
            ("/home/theo/code/", "code"),
            (r"C:\Users\theo\my app", "my app"),
            ("/", "project"),
        ];
        for (cwd, name) in cases {
            let targets = AutoBootstrapWelcomeTargets::default();
            let told = welcome(&json!({ "environmentId": "e" }), cwd, targets);
            assert_eq!(
                told["payload"],
                json!({ "environment": { "environmentId": "e" }, "cwd": cwd, "projectName": name })
            );
        }
    }

    #[test]
    fn names_what_a_client_opens_first() {
        let targets = AutoBootstrapWelcomeTargets {
            bootstrap_project_id: Some("p".to_owned()),
            bootstrap_thread_id: None,
        };
        let told = welcome(&json!({}), "/a", targets);
        assert_eq!(told["payload"]["bootstrapProjectId"], "p");
        assert_eq!(told["payload"].get("bootstrapThreadId"), None);
    }

    #[test]
    fn pulls_each_folder_once_where_the_settings_say_so() {
        let projects = [
            json!({ "id": "a", "workspaceRoot": "/a" }),
            json!({ "id": "b", "workspaceRoot": "/b" }),
            json!({ "id": "c", "workspaceRoot": "/a" }),
        ];
        assert!(folders_to_pull(&projects, &json!({})).is_empty());
        let all = folders_to_pull(&projects, &json!({ "defaultAutoPull": true }));
        assert_eq!(all, ["/a".to_owned(), "/b".to_owned()].into());
        let one = json!({ "projectSettingsOverrides": { "b": { "defaultAutoPull": true } } });
        assert_eq!(folders_to_pull(&projects, &one), ["/b".to_owned()].into());
    }
}
