#![allow(dead_code)]
//! The parts of `Launcher` in `apps/server/src/serviceLauncher.ts` that write the shared service
//! selection: `#selectState`, `#repointServiceUnit` and `#handleUpdateRequest`, with
//! `repointServiceUnit`.
//!
//! The trial and the way back are in [`super::trial`], and the run loop is in
//! `command_line::service_launcher`. The server child is a [`ServiceChild`], and starting the trial
//! after an accepted request (`HANDOFF_DELAY_MS`, `#beginTrial`) is left to the caller.

use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::{Captures, Regex};

use super::restore_marker_path::{
    read_service_state, replace_file_durably, runtime_exists, write_service_state,
};
use super::service_log_path::{BackupSpaceProbe, ProbeFuture, database_backup_blocker};
use super::{ChildRole, ServiceUnit, join_path};
use crate::cloud::service_protocol::{
    PendingServiceUpdate, SERVICE_STATE_FILE, ServiceLauncherParentMessage, ServiceState,
    ServiceUpdateRecord, compare_exact_service_versions, decode_service_unit, encode_service_task,
    is_exact_service_version, service_unit_base_dir_of,
};
use crate::cloud::service_selection_lock::acquire_service_selection_lock;
use crate::list_entries::is_absolute;

// systemd's ExecStart value, or the plist string or task argument before __service-launcher.
// Only the version segment changes, so quoted or escaped paths stay as rendered.
// The launch agent's PATH names a versions directory without the executable; leave it.
static SERVICE_UNIT_PROGRAMS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r#"(?m)^(ExecStart=.*?[\\/]runtime[\\/]versions[\\/])([^\\/\s"]+)([\\/]t3["\s])"#,
        r"(<string>[^<]*?[\\/]runtime[\\/]versions[\\/])([^\\/<]+)([\\/]t3</string>\s*<string>__service-launcher</string>)",
        r#"(<Arguments>--headless "[^"<]*?[\\/]runtime[\\/]versions[\\/])([^\\/"<]+)([\\/]t3\.exe" "__service-launcher")"#,
    ]
    .iter()
    .filter_map(|pattern| Regex::new(pattern).ok())
    .collect()
});

/// `repointServiceUnit`: the unit contents with their program pointed at `version`'s runtime. A
/// unit already at that version or a newer one is returned unchanged: `t3 update` may have
/// repointed it to a later version while this commit was in flight.
fn repoint_service_unit(contents: &str, version: &str) -> String {
    for program in SERVICE_UNIT_PROGRAMS.iter() {
        let Some(found) = program.captures(contents) else {
            continue;
        };
        let current = &found[2];
        if is_exact_service_version(current)
            && compare_exact_service_versions(current, version) >= 0
        {
            return contents.to_owned();
        }
        return program
            .replace(contents, |found: &Captures<'_>| {
                format!("{}{version}{}", &found[1], &found[3])
            })
            .into_owned();
    }
    contents.to_owned()
}

/// What `Launcher` compares to see that nobody else changed the selection.
fn selection_of(state: &ServiceState) -> (&str, Option<(&str, &str)>) {
    let update = state.update.as_ref().map(|update| match update {
        ServiceUpdateRecord::Pending(pending) => (pending.id.as_str(), pending.status.as_str()),
        ServiceUpdateRecord::Committed { id, status, .. }
        | ServiceUpdateRecord::RolledBack { id, status, .. }
        | ServiceUpdateRecord::Failed { id, status, .. } => (id.as_str(), status.as_str()),
    });
    (&state.active_version, update)
}

async fn real_path(directory: &str) -> PathBuf {
    match tokio::fs::canonicalize(directory).await {
        Ok(real) => real,
        Err(_) => std::path::absolute(directory).unwrap_or_else(|_| PathBuf::from(directory)),
    }
}

/// The IPC side of the launcher's server child.
pub trait ServiceChild: Send + Sync {
    fn connected(&self) -> bool;
    fn send(&self, message: ServiceLauncherParentMessage) -> ProbeFuture<Result<(), String>>;
}

/// Whoever asks is this process, so it is still there.
struct NoChild;

impl ServiceChild for NoChild {
    fn connected(&self) -> bool {
        true
    }

    fn send(&self, _: ServiceLauncherParentMessage) -> ProbeFuture<Result<(), String>> {
        Box::pin(std::future::ready(Ok(())))
    }
}

/// `ServiceLauncherChildMessage` of type `request-update`.
pub struct UpdateRequest<'a> {
    pub target_version: &'a str,
    pub db_path: &'a str,
}

/// The options of `Launcher`'s constructor these parts read.
#[derive(Clone, Default)]
pub struct LauncherSelectionOptions {
    pub backup_space_probe: BackupSpaceProbe,
    pub service_unit: Option<ServiceUnit>,
}

/// `Launcher`.
pub struct Launcher {
    base_dir: String,
    state_path: String,
    state: ServiceState,
    options: LauncherSelectionOptions,
}

impl Launcher {
    pub fn new(base_dir: &str, state: ServiceState, options: LauncherSelectionOptions) -> Self {
        Self {
            base_dir: base_dir.to_owned(),
            state_path: join_path(&[base_dir, "runtime", SERVICE_STATE_FILE]),
            state,
            options,
        }
    }

    /// `#selectState`.
    pub(super) async fn select_state(&mut self, next: ServiceState) -> Result<(), String> {
        let release = acquire_service_selection_lock(Path::new(&self.state_path), None)
            .await
            .map_err(|error| error.to_string())?;
        let selected = async {
            let selected = read_service_state(&self.state_path).await?;
            // Local installs replace the selection and clear its update record. An old
            // launcher must not restore its own selection when asked to update again.
            if selection_of(&selected) != selection_of(&self.state) {
                return Err(
                    "Service selection changed. Restart the service before updating.".to_owned(),
                );
            }
            write_service_state(&self.state_path, &next).await
        }
        .await;
        if selected.is_ok() {
            self.state = next;
        }
        release().map_err(|error| error.to_string())?;
        selected
    }

    /// `#repointServiceUnit`. Selection is durable before this best-effort unit reconciliation.
    pub async fn repoint_service_unit(&self, version: &str) {
        self.repoint_service_unit_read_by(version, tokio::fs::read)
            .await;
    }

    pub(crate) async fn repoint_service_unit_read_by<Read, Reading>(
        &self,
        version: &str,
        read: Read,
    ) where
        Read: FnOnce(String) -> Reading,
        Reading: Future<Output = io::Result<Vec<u8>>>,
    {
        let Some(unit) = &self.options.service_unit else {
            return;
        };
        let repointed = async {
            let release = acquire_service_selection_lock(Path::new(&unit.path), None)
                .await
                .map_err(|error| error.to_string())?;
            let repointed = self.repoint_locked(unit, version, read).await;
            release().map_err(|error| error.to_string())?;
            repointed
        }
        .await;
        if let Err(error) = repointed {
            eprintln!(
                "[service-launcher] Could not point {} at t3@{version}: {error}",
                unit.path
            );
        }
    }

    async fn repoint_locked<Read, Reading>(
        &self,
        unit: &ServiceUnit,
        version: &str,
        read: Read,
    ) -> Result<(), String>
    where
        Read: FnOnce(String) -> Reading,
        Reading: Future<Output = io::Result<Vec<u8>>>,
    {
        // The installer writes state before the unit under this lease. Do not
        // acquire its state lease here: the installer takes that lease first.
        let selected = read_service_state(&self.state_path).await?;
        if selection_of(&selected) != selection_of(&self.state) {
            return Ok(());
        }
        let bytes = read(unit.path.clone())
            .await
            .map_err(|error| error.to_string())?;
        let contents = decode_service_unit(&bytes);
        let Some(installed_base_dir) = service_unit_base_dir_of(&contents) else {
            return Ok(());
        };
        if real_path(&installed_base_dir).await != real_path(&self.base_dir).await {
            return Ok(());
        }
        let repointed = repoint_service_unit(&contents, version);
        if repointed != contents {
            let encoded = if unit.path.ends_with(".xml") {
                encode_service_task(&repointed)
            } else {
                repointed.into_bytes()
            };
            replace_file_durably(&unit.path, &encoded).await?;
        }
        // A previous rename may have succeeded before reload failed.
        (unit.reload)().await;
        Ok(())
    }

    /// `#handleUpdateRequest`, up to its answer. `Some` is the update the child was told is
    /// accepted.
    pub async fn handle_update_request(
        &mut self,
        role: ChildRole,
        version: &str,
        child: &dyn ServiceChild,
        message: UpdateRequest<'_>,
    ) -> Result<Option<PendingServiceUpdate>, String> {
        let next = match self.accept_update(role, version, child, &message).await {
            Ok(Some(pending)) => pending,
            Ok(None) => return Ok(None),
            Err(reason) => {
                child
                    .send(ServiceLauncherParentMessage::UpdateRejected { reason })
                    .await?;
                return Ok(None);
            }
        };
        child
            .send(ServiceLauncherParentMessage::UpdateAccepted {
                update_id: next.id.clone(),
            })
            .await?;
        Ok(Some(next))
    }

    /// For `t3 update` and for a server without Node, neither of which has the launcher's IPC
    /// channel: selects the update, which the launcher tries as soon as it starts or the server of
    /// `version` has ended. `Err` is why not.
    pub async fn request_update(
        &mut self,
        version: &str,
        message: UpdateRequest<'_>,
    ) -> Result<PendingServiceUpdate, String> {
        let accepted = self.accept_update(ChildRole::Active, version, &NoChild, &message);
        let gone = || "The service launcher took no update.".to_owned();
        accepted.await?.ok_or_else(gone)
    }

    /// Only where no launcher can have begun with it.
    pub async fn withdraw_update(&mut self) -> Result<(), String> {
        self.select_state(ServiceState {
            update: None,
            ..self.state.clone()
        })
        .await
    }

    /// `Err` is the reason to reject; `None` leaves a child that disconnected unanswered.
    async fn accept_update(
        &mut self,
        role: ChildRole,
        version: &str,
        child: &dyn ServiceChild,
        message: &UpdateRequest<'_>,
    ) -> Result<Option<PendingServiceUpdate>, String> {
        let reject = |reason: &str| Err(reason.to_owned());
        if role != ChildRole::Active {
            return reject("Only the active server can request an update.");
        }
        if version != self.state.active_version {
            return reject("The requesting server is not the selected active version.");
        }
        if matches!(self.state.update, Some(ServiceUpdateRecord::Pending(_))) {
            return reject("Another server update is already pending.");
        }
        if !is_exact_service_version(message.target_version) {
            return reject("The requested target is not an exact version.");
        }
        if compare_exact_service_versions(message.target_version, version) <= 0 {
            return reject("Remote updates must select a newer server version.");
        }
        if !is_absolute(message.db_path) {
            return reject("The requested database path is not absolute.");
        }
        if !runtime_exists(&self.base_dir, message.target_version).await {
            return reject("The requested target runtime is missing or incomplete.");
        }
        // Failed checks must refuse updates rather than stop the server with unknown backup capacity.
        let backup_blocker = database_backup_blocker(
            &self.base_dir,
            message.db_path,
            &self.options.backup_space_probe,
        )
        .await
        .unwrap_or_else(|error| {
            Some(format!(
                "Could not check that the database backup fits before updating: {error}. The server was not stopped."
            ))
        });
        if !child.connected() {
            return Ok(None);
        }
        if let Some(blocker) = backup_blocker {
            return Err(blocker);
        }
        let pending = PendingServiceUpdate {
            id: uuid::Uuid::new_v4().to_string(),
            from_version: version.to_owned(),
            target_version: message.target_version.to_owned(),
            db_path: message.db_path.to_owned(),
            status: "pending".to_owned(),
        };
        self.select_state(ServiceState {
            update: Some(ServiceUpdateRecord::Pending(pending.clone())),
            ..self.state.clone()
        })
        .await?;
        Ok(Some(pending))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn repoints_only_the_version_of_an_older_program() {
        let systemd = |version: &str| {
            format!(
                "[Service]\nExecStart=\"/home/a b/.t3/runtime/versions/{version}/t3\" __service-launcher\nEnvironment=PATH=/home/a b/.t3/runtime/versions/1.0.0\n"
            )
        };
        let plist = |version: &str| {
            format!(
                "<array>\n<string>/Users/t/.t3/runtime/versions/{version}/t3</string>\n  <string>__service-launcher</string>\n</array>"
            )
        };
        let task = |version: &str| {
            format!(
                r#"<Arguments>--headless "C:\Users\t\.t3\runtime\versions\{version}\t3.exe" "__service-launcher" "--base-dir" "C:\Users\t\.t3"</Arguments>"#
            )
        };
        for unit in [&systemd as &dyn Fn(&str) -> String, &plist, &task] {
            assert_eq!(repoint_service_unit(&unit("1.2.2"), "1.2.3"), unit("1.2.3"));
            assert_eq!(repoint_service_unit(&unit("1.2.4"), "1.2.3"), unit("1.2.4"));
        }
        assert_eq!(
            repoint_service_unit("ExecStart=/usr/bin/t3 serve\n", "1.2.3"),
            "ExecStart=/usr/bin/t3 serve\n"
        );
    }
}
