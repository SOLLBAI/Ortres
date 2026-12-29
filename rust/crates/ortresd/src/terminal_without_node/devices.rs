//! `OrtresdDevices.ts` for a server without Node: the settings and secrets of the device service.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use ortres_shared::host_process::repaired_environment;
use ortres_shared::node_runtime::{HostProcess, NodeRuntimeFeature, resolve_node_executable};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use super::Answer;
use crate::device::device_service::live::DEVICES;
use crate::forge_without_node::UpdateSettings;
use crate::git_without_node::ReadSettings;
use crate::server_secret_resolver::SecretReference;
use crate::settings_secret_value::is_secret_reference;
use crate::without_node::feeds::Events;

pub type ReadSecrets =
    Arc<dyn Fn(Vec<SecretReference>) -> BoxFuture<'static, Vec<Option<String>>> + Send + Sync>;

const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(30);

/// What the device service reads of the settings.
const PARTS: [&str; 7] = [
    "enableDeviceSupport",
    "enableAgentDeviceAccess",
    "deviceOnboardingCompleted",
    "deviceHosts",
    "easDeviceHosts",
    "simlockDeviceHosts",
    "simlockDeviceHostsEnabled",
];

fn device_settings(settings: &Value) -> Value {
    let mut parts: Map<String, Value> = PARTS
        .into_iter()
        .map(|part| (part.to_owned(), settings[part].clone()))
        .collect();
    let providers = settings["secretProviders"].as_object();
    let labels: Map<String, Value> = providers
        .into_iter()
        .flatten()
        .map(|(id, provider)| (id.clone(), json!({ "label": provider["label"] })))
        .collect();
    parts.insert("secretProviders".to_owned(), labels.into());
    parts.into()
}

/// The Node that runs the device tools. Where there is none, this program stands for a packaged
/// server, whose device service says that Node is missing.
fn node_of_this_machine() -> Value {
    let packaged = HostProcess {
        is_executable: true,
        ..HostProcess::current()
    };
    match resolve_node_executable(NodeRuntimeFeature::LocalDeviceSupport, None, &packaged) {
        Ok(node) => json!({
            "executablePath": node,
            "isExecutable": false,
            "ownLauncher": packaged.executable_path,
        }),
        Err(_) => json!({ "executablePath": packaged.executable_path, "isExecutable": true }),
    }
}

pub struct Devices {
    settings: ReadSettings,
    update: UpdateSettings,
    secrets: ReadSecrets,
    /// Held over a read, so that a later revision never carries earlier settings.
    revision: Mutex<u64>,
}

impl Devices {
    pub fn new(settings: ReadSettings, update: UpdateSettings, secrets: ReadSecrets) -> Arc<Self> {
        Arc::new(Self {
            settings,
            update,
            secrets,
            revision: Mutex::default(),
        })
    }

    async fn snapshot(&self) -> Answer {
        let mut revision = self.revision.lock().await;
        let settings = (self.settings)().await;
        let settings = settings.ok_or_else(|| "The settings cannot be read".to_owned())?;
        *revision += 1;
        Ok(json!({ "revision": *revision, "settings": device_settings(&settings) }))
    }

    pub(super) async fn update(&self, patch: Value) -> Answer {
        (self.update)(patch).await?;
        self.snapshot().await
    }

    pub(super) async fn read_secrets(&self, references: &Value) -> Answer {
        let invalid = || "Expected secret references".to_owned();
        let read = |value: &Value| {
            let reference = is_secret_reference(value)?;
            Some(SecretReference {
                provider: reference.provider,
                reference: reference.reference,
            })
        };
        let references = references.as_array().ok_or_else(invalid)?;
        let references: Option<Vec<_>> = references.iter().map(read).collect();
        Ok(json!((self.secrets)(references.ok_or_else(invalid)?).await))
    }

    /// `sendSettings`: the settings now, which start the service, and after each of `changes`,
    /// whose first stands for now. Never ends before they do.
    pub async fn follow(&self, base_dir: &Path, mut changes: Events) {
        let mut wait: Option<Duration> = None;
        loop {
            tokio::select! {
                change = changes.next() => {
                    if change.is_none() {
                        return;
                    }
                    wait = None;
                }
                () = tokio::time::sleep(wait.unwrap_or_default()), if wait.is_some() => {}
            }
            wait = if self.send(base_dir).await.is_some() {
                None
            } else {
                // Not why: it can hold what the settings hold.
                tracing::warn!("Could not send the device settings");
                Some(wait.map_or(FIRST_RETRY, |wait| (wait * 2).min(LAST_RETRY)))
            };
        }
    }

    async fn send(&self, base_dir: &Path) -> Option<()> {
        let devices = DEVICES.get()?;
        let mut sent = self.snapshot().await.ok()?;
        sent["baseDir"] = json!(base_dir.to_string_lossy());
        sent["process"] = tokio::task::spawn_blocking(node_of_this_machine)
            .await
            .ok()?;
        sent["environment"] = repaired_environment().variables().into_iter().collect();
        devices.receive_settings(&sent).await.ok()
    }
}
