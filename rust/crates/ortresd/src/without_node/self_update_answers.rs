//! What Node answers for an update of the server (OrtresdSelfUpdate.ts). Node's launcher is asked
//! over an IPC channel. Here the server selects the update itself in the launcher's state file, by
//! the launcher's checks, and ends. The launcher then finds the update and tries it.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use ortres_protocol::message::error_defect;
use ortres_shared::cli_release::CLI_RELEASE_BASE_URL_ENV;
use ortres_shared::host_process;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::options::Options;
use super::work_answers::{Answer, text as text_of};
use super::{facts, text};
use crate::node_calls::AnswerHere;
use crate::service_launcher::launcher::{Launcher, LauncherSelectionOptions, UpdateRequest};
use crate::service_launcher::restore_marker_path::{read_service_state, service_state_path};
use crate::service_launcher::service_log_path::BackupSpaceProbe;

/// Of every launcher so far that starts a server without Node. The launcher can be older than this
/// server, so one with another protocol has to say so when it starts a server.
const LAUNCHER_PROTOCOL: u32 = 4;
/// `HANDOFF_DELAY_MS`: for the answer to reach the client.
const HANDOFF_DELAY: Duration = Duration::from_secs(2);

struct Server {
    base_dir: String,
    db_path: String,
    mode: &'static str,
    version: String,
    is_supervised: bool,
    space: BackupSpaceProbe,
    /// Ends the server.
    restart: Arc<Notify>,
}

impl Server {
    fn facts(&self) -> Value {
        json!({
            "version": self.version,
            "platform": host_process::platform(),
            "arch": host_process::architecture(),
            "executablePath": host_process::executable_path(),
            "mode": self.mode,
            "baseDir": self.base_dir,
            "dbPath": self.db_path,
            "desktopHostControlFd": null,
            "launcherProtocol": self.is_supervised.then_some(LAUNCHER_PROTOCOL),
            "releaseBaseUrl": std::env::var(CLI_RELEASE_BASE_URL_ENV).ok(),
            // A server without Node does not start where a policy applies.
            "policy": null,
            "runsWithoutNode": true,
        })
    }

    async fn select(&self, target_version: &str, db_path: &str) -> Result<String, String> {
        if !self.is_supervised {
            return Err("This server is not managed by the launcher.".to_owned());
        }
        let state = read_service_state(&service_state_path(&self.base_dir)).await?;
        let options = LauncherSelectionOptions {
            backup_space_probe: self.space.clone(),
            service_unit: None,
        };
        let mut launcher = Launcher::new(&self.base_dir, state, options);
        let request = UpdateRequest {
            target_version,
            db_path,
        };
        let selected = launcher.request_update(&self.version, request).await?;
        Ok(selected.id)
    }

    async fn request(&self, target_version: &str, db_path: &str) -> Value {
        match self.select(target_version, db_path).await {
            Ok(update_id) => {
                let restart = Arc::clone(&self.restart);
                tokio::spawn(async move {
                    tokio::time::sleep(HANDOFF_DELAY).await;
                    restart.notify_one();
                });
                json!({ "updateId": update_id })
            }
            Err(reason) => json!({
                "reason": reason,
                "cause": error_defect("ServiceLauncherRejectedError", &reason),
            }),
        }
    }

    async fn asked(self: Arc<Self>, payload: Value) -> Answer {
        let target_version = text_of(&payload, "targetVersion")?;
        let db_path = text_of(&payload, "dbPath")?;
        Ok(self.request(&target_version, &db_path).await)
    }

    fn answer_here(self) -> AnswerHere {
        let server = Arc::new(self);
        Box::new(move |tag, payload| {
            let answer = match tag {
                "selfUpdateFacts" => server.facts(),
                "selfUpdateRequestLauncher" => {
                    return Some(Arc::clone(&server).asked(payload.clone()).boxed());
                }
                // Nothing in this server removes runtimes, so an install needs no hold.
                "selfUpdateInstallHold" | "selfUpdateInstallHoldRelease" => json!({}),
                "selfUpdateInstallHoldRenew" => json!(true),
                _ => return None,
            };
            Some(std::future::ready(Ok(answer)).boxed())
        })
    }
}

/// `restart` ends the server, which the launcher that started it then notices.
pub fn answer_here(options: &Options, restart: &Arc<Notify>) -> anyhow::Result<AnswerHere> {
    let database = Path::new("userdata").join("statev2.sqlite");
    let server = Server {
        base_dir: text(&options.base_dir)?.to_owned(),
        db_path: text(&options.base_dir.join(database))?.to_owned(),
        mode: options.mode.name(),
        version: facts::app_version().unwrap_or_default(),
        is_supervised: options.is_supervised,
        space: BackupSpaceProbe::of_host(),
        restart: Arc::clone(restart),
    };
    Ok(server.answer_here())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "self_update_answers_tests.rs"]
mod tests;
