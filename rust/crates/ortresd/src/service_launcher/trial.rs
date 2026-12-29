//! The trial of a selected update, its commit and the way back: `#startTrial`, `#handlePrepared`,
//! `#returnToPrevious` and `#idleWhileStateDirOwned` of `Launcher` in
//! `apps/server/src/serviceLauncher.ts`.
//!
//! Node's launcher and server talk over an IPC channel, which this program can neither open nor
//! hand on. Here the server on trial says that it is ready in a file, and the state file that the
//! launcher then writes is the answer ([`super::trial_server`]). Every step is on the disk before
//! the next one begins, so a launcher that was killed goes on from what it finds.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde_json::json;

use super::launcher::{Launcher, LauncherSelectionOptions};
use super::restore_marker_path::{
    database_restore_pending, discard_database_backup, read_service_state, restore_database_backup,
    runtime_exists, service_state_path, terminal_update, update_record_value,
    wait_for_ortresd_exit,
};
use super::service_log_path::backup_database_once;
use super::{DISK_SPACE_RETRY_MS, PREPARED_TIMEOUT_MS, STATE_DIR_OWNED_EXIT_CODE, join_path};
use crate::cloud::service_protocol::{
    PendingServiceUpdate, SERVICE_LAUNCHER_PROTOCOL, ServiceState, ServiceUpdateRecord,
};
use crate::server_ownership::{
    AcquireServerOwnershipError, HeldOwnershipLock, hold_server_ownership_lock,
};
use crate::server_runtime_state::read_live_server_runtime_state;

/// How often the launcher looks for what the server on trial says.
const LOOK: Duration = Duration::from_millis(250);
const OWNER_LOOK: Duration = Duration::from_secs(1);
const RETRY: Duration = Duration::from_millis(DISK_SPACE_RETRY_MS);
const PREPARED_TIMEOUT: Duration = Duration::from_millis(PREPARED_TIMEOUT_MS);
const ORTRESD_STOP_LIMIT: Duration = Duration::from_secs(20);

/// Where a server on trial says which update it is ready for.
pub fn prepared_path(base_dir: &str) -> String {
    join_path(&[base_dir, "runtime", ".service-update-prepared"])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// With the exit code, unless a signal ended it.
    Ended(Option<i32>),
    /// The launcher was asked to stop.
    Asked,
    Elapsed,
}

/// What a trial does to this system. The tests make it up.
pub trait Machine {
    type Server;

    /// `context` is for `SERVICE_LAUNCHER_CONTEXT_ENV`.
    fn start(&mut self, version: &str, context: &str) -> Result<Self::Server, String>;
    /// Waits for one of the events. A server that ended comes first.
    async fn watch(&mut self, server: &mut Self::Server, time: Duration) -> Event;
    async fn stop(&mut self, server: Self::Server);
    /// `false` when the launcher was asked to stop meanwhile.
    async fn wait(&mut self, time: Duration) -> bool;
    /// Waits for the free space that a server needs. `false` as for `wait`.
    async fn wait_for_space(&mut self) -> bool;
    fn log(&self, text: &str);
}

pub enum Outcome<Server> {
    /// The update is committed, and this server goes on as the active one.
    Committed(Server),
    /// The version from before is selected again and has to be started.
    Returned,
    /// The launcher was asked to stop. The update goes on when it starts again.
    Asked(Option<Server>),
    /// Another server has the home. The update is tried once that one is gone.
    Owned,
}

enum Home {
    Free(HeldOwnershipLock),
    /// By a server that serves, so what it writes has to stay.
    Used,
    Asked,
}

struct Trial<'a, M> {
    machine: &'a mut M,
    base_dir: &'a str,
    launcher: Launcher,
    state: ServiceState,
    pending: PendingServiceUpdate,
}

/// Tries `pending`, or goes on with it where a launcher before this one ended.
pub async fn go_on<M: Machine>(
    machine: &mut M,
    base_dir: &str,
    state: &ServiceState,
    pending: &PendingServiceUpdate,
    options: LauncherSelectionOptions,
) -> Result<Outcome<M::Server>, String> {
    let mut trial = Trial {
        machine,
        base_dir,
        launcher: Launcher::new(base_dir, state.clone(), options),
        state: state.clone(),
        pending: pending.clone(),
    };
    let is_restoring = database_restore_pending(base_dir, pending).await;
    if is_restoring.map_err(|error| error.to_string())? {
        return trial.go_back("failed", "rollback-interrupted").await;
    }
    if !runtime_exists(base_dir, &pending.target_version).await {
        return trial.go_back("failed", "target-runtime-missing").await;
    }
    trial.start().await
}

/// What a launcher that was killed after a trial may have left undone.
pub async fn finish(base_dir: &str, state: &ServiceState, options: LauncherSelectionOptions) {
    let (id, is_committed) = match &state.update {
        Some(ServiceUpdateRecord::Committed { id, .. }) => (id, true),
        Some(
            ServiceUpdateRecord::RolledBack { id, .. } | ServiceUpdateRecord::Failed { id, .. },
        ) => (id, false),
        Some(ServiceUpdateRecord::Pending(_)) | None => return,
    };
    let _ = discard_database_backup(base_dir, id).await;
    if is_committed {
        let launcher = Launcher::new(base_dir, state.clone(), options);
        launcher.repoint_service_unit(&state.active_version).await;
    }
}

impl<M: Machine> Trial<'_, M> {
    async fn commit(&mut self) -> Result<(), String> {
        let Err(error) = self.select("committed", None).await else {
            return Ok(());
        };
        // The file can be in place although an error came after it, and the server then goes on.
        let state = read_service_state(&service_state_path(self.base_dir)).await;
        match state.map(|state| state.update) {
            Ok(Some(ServiceUpdateRecord::Committed { id, .. })) if id == self.pending.id => Ok(()),
            _ => Err(error),
        }
    }

    async fn select(&mut self, status: &str, reason: Option<&str>) -> Result<(), String> {
        let active_version = match status {
            "committed" => &self.pending.target_version,
            _ => &self.pending.from_version,
        };
        let next = ServiceState {
            active_version: active_version.clone(),
            update: Some(terminal_update(&self.pending, status, reason)),
            ..self.state.clone()
        };
        self.launcher.select_state(next).await
    }

    /// A trial that a killed launcher left behind has the home too, but says nowhere that it
    /// serves, and ends by itself when nobody commits it.
    async fn home(&mut self) -> Result<Home, String> {
        let state = Path::new(self.base_dir)
            .join("userdata")
            .join("server-runtime.json");
        loop {
            match hold_server_ownership_lock(&state) {
                Ok(lock) => return Ok(Home::Free(lock)),
                Err(AcquireServerOwnershipError::AlreadyRunning(_)) => {}
                Err(error) => return Err(error.to_string()),
            }
            if read_live_server_runtime_state(&state).is_some() {
                return Ok(Home::Used);
            }
            if !self.machine.wait(OWNER_LOOK).await {
                return Ok(Home::Asked);
            }
        }
    }

    async fn start(&mut self) -> Result<Outcome<M::Server>, String> {
        if !self.machine.wait_for_space().await {
            return Ok(Outcome::Asked(None));
        }
        let held = match self.home().await? {
            Home::Free(held) => held,
            Home::Used => return self.leave_to_its_owner().await,
            Home::Asked => return Ok(Outcome::Asked(None)),
        };
        if let Err(error) = self.back_up().await {
            drop(held);
            let text = format!("Could not back up the database before the update: {error}");
            self.machine.log(&text);
            return self.go_back("failed", "db-backup-failed").await;
        }
        drop(held);
        let mut server = match self.start_server().await {
            Ok(server) => server,
            Err(error) => {
                self.machine.log(&error);
                return self.go_back("failed", "candidate-start-failed").await;
            }
        };
        let mut waited = Duration::ZERO;
        loop {
            match self.machine.watch(&mut server, LOOK).await {
                Event::Asked => return Ok(Outcome::Asked(Some(server))),
                Event::Ended(Some(STATE_DIR_OWNED_EXIT_CODE)) => {
                    return self.leave_to_its_owner().await;
                }
                Event::Ended(code) => {
                    let code = code.map_or_else(|| "signal".to_owned(), |code| code.to_string());
                    let reason = format!("candidate-exited:{code}");
                    return self.go_back("rolled-back", &reason).await;
                }
                Event::Elapsed => waited += LOOK,
            }
            let ready_for = tokio::fs::read_to_string(prepared_path(self.base_dir)).await;
            let reason = match ready_for.ok().as_deref().map(str::trim) {
                Some(id) if id == self.pending.id => match self.commit().await {
                    Ok(()) => return Ok(self.committed(server).await),
                    Err(error) => {
                        self.machine.log(&error);
                        "commit-failed"
                    }
                },
                Some(id) if !id.is_empty() => "invalid-prepared",
                _ if waited >= PREPARED_TIMEOUT => "prepared-timeout",
                _ => continue,
            };
            self.machine.stop(server).await;
            return self.go_back("rolled-back", reason).await;
        }
    }

    async fn back_up(&self) -> Result<(), String> {
        wait_for_ortresd_exit(&self.pending.db_path, ORTRESD_STOP_LIMIT).await?;
        backup_database_once(self.base_dir, &self.pending, &AtomicBool::new(false)).await
    }

    async fn start_server(&mut self) -> Result<M::Server, String> {
        // What a trial before this one said is not said by this server.
        let prepared = prepared_path(self.base_dir);
        match tokio::fs::remove_file(&prepared).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("Could not remove {prepared}: {error}"));
            }
            _ => {}
        }
        let version = &self.pending.target_version;
        let context = json!({
            "protocol": SERVICE_LAUNCHER_PROTOCOL,
            "childVersion": version,
            "update": update_record_value(&ServiceUpdateRecord::Pending(self.pending.clone())),
        });
        let server = self.machine.start(version, &context.to_string())?;
        let text = format!("Trying t3@{version} for the update.");
        self.machine.log(&text);
        Ok(server)
    }

    async fn committed(&mut self, server: M::Server) -> Outcome<M::Server> {
        let version = &self.pending.target_version;
        self.machine.log(&format!("Updated to t3@{version}."));
        let _ = tokio::fs::remove_file(prepared_path(self.base_dir)).await;
        let _ = discard_database_backup(self.base_dir, &self.pending.id).await;
        self.launcher.repoint_service_unit(version).await;
        Outcome::Committed(server)
    }

    /// The other server may have changed the database, so no later trial may put back the copy from
    /// before. The update stays selected only once that copy is gone.
    async fn leave_to_its_owner(&mut self) -> Result<Outcome<M::Server>, String> {
        let discarded = discard_database_backup(self.base_dir, &self.pending.id).await;
        if discarded.is_err() {
            self.select("failed", Some("state-dir-owned")).await?;
        }
        Ok(Outcome::Owned)
    }

    /// The server on trial has ended. Nothing starts before the database is as it was.
    async fn go_back(&mut self, status: &str, reason: &str) -> Result<Outcome<M::Server>, String> {
        let from = &self.pending.from_version;
        let target = &self.pending.target_version;
        self.machine.log(&format!(
            "The update to t3@{target} did not work ({reason}). Going back to t3@{from}."
        ));
        loop {
            if !self.machine.wait_for_space().await {
                return Ok(Outcome::Asked(None));
            }
            let _held = match self.home().await? {
                Home::Free(held) => held,
                Home::Asked => return Ok(Outcome::Asked(None)),
                Home::Used => {
                    let is_restoring = database_restore_pending(self.base_dir, &self.pending).await;
                    if !is_restoring.map_err(|error| error.to_string())? {
                        return self.leave_to_its_owner().await;
                    }
                    // Half of the files are from before, so the copy has to go back all the same.
                    if !self.machine.wait(RETRY).await {
                        return Ok(Outcome::Asked(None));
                    }
                    continue;
                }
            };
            let Err(error) = self.restore().await else {
                break;
            };
            self.machine.log(&format!(
                "Could not put the database back: {error}. Trying again in {} s.",
                RETRY.as_secs()
            ));
            if !self.machine.wait(RETRY).await {
                return Ok(Outcome::Asked(None));
            }
        }
        self.select(status, Some(reason)).await?;
        let _ = tokio::fs::remove_file(prepared_path(self.base_dir)).await;
        let _ = discard_database_backup(self.base_dir, &self.pending.id).await;
        Ok(Outcome::Returned)
    }

    async fn restore(&self) -> Result<(), String> {
        wait_for_ortresd_exit(&self.pending.db_path, ORTRESD_STOP_LIMIT).await?;
        restore_database_backup(self.base_dir, &self.pending).await
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "trial_tests.rs"]
mod tests;
