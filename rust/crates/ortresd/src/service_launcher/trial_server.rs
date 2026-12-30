//! The server's side of a trial ([`super::trial`]): the channel of `ServiceLauncherClient`, over
//! files.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ortres_shared::host_process;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::restore_marker_path::{
    read_service_state, replace_file_durably, service_state_path, update_record_value,
};
use super::trial::prepared_path;
use crate::cloud::service_launcher_client::{
    self, HostProcess, SendFuture, ServiceLauncherClientError, ServiceLauncherProcess,
    ServiceLauncherProcessEvent,
};
use crate::cloud::service_protocol::{
    SERVICE_LAUNCHER_CONTEXT_ENV, ServiceLauncherChildMessage, ServiceUpdateRecord,
    decode_service_launcher_context,
};

const LOOK: Duration = Duration::from_millis(100);

struct Files {
    base_dir: String,
    update_id: String,
}

impl ServiceLauncherProcess for Files {
    fn connected(&self) -> bool {
        true
    }

    fn send(&self, message: ServiceLauncherChildMessage) -> SendFuture {
        let path = prepared_path(&self.base_dir);
        Box::pin(async move {
            match message {
                ServiceLauncherChildMessage::Prepared { update_id } => {
                    replace_file_durably(&path, update_id.as_bytes()).await
                }
                ServiceLauncherChildMessage::RequestUpdate { .. } => {
                    Err("This launcher takes no request for an update.".to_owned())
                }
            }
        })
    }

    fn on(&self) -> UnboundedReceiver<ServiceLauncherProcessEvent> {
        let (events, received) = unbounded_channel();
        let state_path = service_state_path(&self.base_dir);
        let update_id = self.update_id.clone();
        tokio::spawn(async move {
            while !events.is_closed() {
                tokio::time::sleep(LOOK).await;
                // On Windows a read can meet the moment in which the file is replaced.
                let Ok(state) = read_service_state(&state_path).await else {
                    continue;
                };
                let event = match state.update {
                    Some(ServiceUpdateRecord::Pending(update)) if update.id == update_id => {
                        continue;
                    }
                    Some(ServiceUpdateRecord::Committed { id, .. }) if id == update_id => {
                        ServiceLauncherProcessEvent::Message(
                            json!({ "type": "committed", "updateId": id }),
                        )
                    }
                    _ => ServiceLauncherProcessEvent::Disconnect,
                };
                let _ = events.send(event);
                return;
            }
        });
        received
    }
}

async fn confirm_as(
    base_dir: &str,
    host: HostProcess,
    version: &str,
) -> Result<Option<Value>, ServiceLauncherClientError> {
    let context = host.environment.get(SERVICE_LAUNCHER_CONTEXT_ENV);
    let context = context.and_then(|context| decode_service_launcher_context(context));
    let update = match context.and_then(|context| context.update) {
        Some(ServiceUpdateRecord::Pending(update)) => update,
        // How the launcher settled an earlier update: after a rollback, what it went back from.
        settled => return Ok(settled.as_ref().map(update_record_value)),
    };
    // A program that an agent of a service starts has the context of that service.
    let state = read_service_state(&service_state_path(base_dir)).await;
    let is_on_trial = state.is_ok_and(|state| {
        matches!(state.update, Some(ServiceUpdateRecord::Pending(selected)) if selected == update)
    });
    if !is_on_trial {
        return Ok(None);
    }
    let files = Arc::new(Files {
        base_dir: base_dir.to_owned(),
        update_id: update.id,
    });
    let client = service_launcher_client::make(files, host, version)?;
    let outcome = client.prepare_trial(base_dir).await?;
    Ok(outcome.as_ref().map(update_record_value))
}

/// Returns at once unless a launcher started this server for a trial. Otherwise the server has to
/// listen and to have its database ready, and must not have begun any work: once this returns,
/// there is no way back to the version from before, and when this fails, it has to end.
///
/// Answers the `updateOutcome` of the `ready` event.
pub async fn confirm(
    base_dir: &str,
    version: &str,
) -> Result<Option<Value>, ServiceLauncherClientError> {
    let environment: HashMap<_, _> = host_process::environment()
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
        .collect();
    let host = HostProcess {
        environment,
        platform: host_process::platform().to_owned(),
        working_directory: host_process::working_directory(),
    };
    confirm_as(base_dir, host, version).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::restore_marker_path::{terminal_update, write_service_state};
    use super::*;
    use crate::cloud::service_launcher_client::ServiceLauncherOperation;
    use crate::cloud::service_protocol::{
        PendingServiceUpdate, SERVICE_LAUNCHER_PROTOCOL, ServiceState,
    };

    const NEW: &str = "1.2.0";

    fn pending(base_dir: &str) -> PendingServiceUpdate {
        PendingServiceUpdate {
            id: "one".to_owned(),
            from_version: "1.1.0".to_owned(),
            target_version: NEW.to_owned(),
            db_path: format!("{base_dir}/userdata/statev2.sqlite"),
            status: "pending".to_owned(),
        }
    }

    async fn select(base_dir: &str, active_version: &str, update: ServiceUpdateRecord) {
        let state = ServiceState {
            protocol: SERVICE_LAUNCHER_PROTOCOL,
            active_version: active_version.to_owned(),
            update: Some(update),
        };
        let path = service_state_path(base_dir);
        write_service_state(&path, &state).await.unwrap();
    }

    /// Of no platform, so that no launcher and no watch of this machine is touched.
    fn host(update: &PendingServiceUpdate) -> HostProcess {
        let context = json!({
            "protocol": SERVICE_LAUNCHER_PROTOCOL,
            "childVersion": NEW,
            "update": update_record_value(&ServiceUpdateRecord::Pending(update.clone())),
        });
        HostProcess {
            environment: [(SERVICE_LAUNCHER_CONTEXT_ENV.to_owned(), context.to_string())].into(),
            platform: "none".to_owned(),
            working_directory: String::new(),
        }
    }

    #[tokio::test]
    async fn waits_until_the_launcher_selected_it() {
        let folder = tempfile::tempdir().unwrap();
        let base_dir = folder.path().to_string_lossy().into_owned();
        let update = pending(&base_dir);
        select(
            &base_dir,
            "1.1.0",
            ServiceUpdateRecord::Pending(update.clone()),
        )
        .await;
        let launcher = async {
            let prepared = prepared_path(&base_dir);
            while std::fs::read_to_string(&prepared).ok().as_deref() != Some("one") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            select(&base_dir, NEW, terminal_update(&update, "committed", None)).await;
        };
        let (confirmed, ()) = tokio::join!(confirm_as(&base_dir, host(&update), NEW), launcher);
        let committed = json!({
            "id": "one",
            "fromVersion": "1.1.0",
            "targetVersion": NEW,
            "status": "committed",
        });
        assert_eq!(confirmed, Ok(Some(committed)));
    }

    #[tokio::test]
    async fn ends_when_the_launcher_went_back() {
        let folder = tempfile::tempdir().unwrap();
        let base_dir = folder.path().to_string_lossy().into_owned();
        let update = pending(&base_dir);
        select(
            &base_dir,
            "1.1.0",
            ServiceUpdateRecord::Pending(update.clone()),
        )
        .await;
        let launcher = async {
            while !std::path::Path::new(&prepared_path(&base_dir)).exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let outcome = terminal_update(&update, "rolled-back", Some("prepared-timeout"));
            select(&base_dir, "1.1.0", outcome).await;
        };
        let (confirmed, ()) = tokio::join!(confirm_as(&base_dir, host(&update), NEW), launcher);
        assert_eq!(
            confirmed.unwrap_err().operation,
            ServiceLauncherOperation::Disconnect
        );
    }

    #[tokio::test]
    async fn tells_how_an_earlier_update_ended() {
        let update = pending("/nowhere");
        let mut settled = host(&update);
        let rolled_back = terminal_update(&update, "rolled-back", Some("prepared-timeout"));
        let context = json!({
            "protocol": SERVICE_LAUNCHER_PROTOCOL,
            "childVersion": "1.1.0",
            "update": update_record_value(&rolled_back),
        });
        settled
            .environment
            .insert(SERVICE_LAUNCHER_CONTEXT_ENV.to_owned(), context.to_string());

        let outcome = confirm_as("/nowhere", settled, "1.1.0").await;

        assert_eq!(outcome, Ok(Some(update_record_value(&rolled_back))));
    }

    #[tokio::test]
    async fn is_on_no_trial_without_a_context_or_with_an_old_one() {
        let folder = tempfile::tempdir().unwrap();
        let base_dir = folder.path().to_string_lossy().into_owned();
        let update = pending(&base_dir);
        let none = HostProcess::default();
        assert_eq!(confirm_as(&base_dir, none, NEW).await, Ok(None));
        let committed = terminal_update(&update, "committed", None);
        select(&base_dir, NEW, committed).await;
        assert_eq!(confirm_as(&base_dir, host(&update), NEW).await, Ok(None));
        assert!(!std::path::Path::new(&prepared_path(&base_dir)).exists());
    }
}
