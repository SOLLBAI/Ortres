//! `server.getSettings` and `server.updateSettings` (apps/server/src/ws.ts) from the settings here.
//! Their scopes are checked before they are asked for.

use std::sync::Arc;

use futures::FutureExt as _;
use ortres_protocol::CauseReason;
use serde_json::{Map, Value, json};

use super::view::for_client;
use super::{Settings, SettingsError, SettingsService};
use crate::device::local_ssh_device_host::remote_ssh_device_hosts;
use crate::device::ssh_device_host::SshDeviceHostConfig;
use crate::device_test_host::{DeviceTestHost, is_this_machine};
use crate::node_calls::AnswerHere;
use crate::server_settings::{GET_SETTINGS, SettingsClient};
use crate::server_settings_codec::encode_server_settings;
use crate::server_update_settings::{UPDATE_SETTINGS, Update};

/// For [`crate::node_calls::NodeCalls::answer_here`]; asked by [`crate::server_settings::ask_owner`].
pub fn answer_here(service: SettingsService, device_hosts: Arc<DeviceTestHost>) -> AnswerHere {
    Box::new(move |tag, asked| {
        let client = SettingsClient {
            secret_references: asked["secretReferences"] == true,
            http_usage_limit_sources: asked["httpUsageLimitSources"] == true,
        };
        let service = service.clone();
        match tag {
            GET_SETTINGS => {
                Some(async move { answer(&service, service.get().await, client) }.boxed())
            }
            UPDATE_SETTINGS => {
                let mut update = Update::read(&asked["input"])?;
                let device_hosts = Arc::clone(&device_hosts);
                Some(
                    async move {
                        keep_remote_hosts(&mut update.patch, device_hosts).await;
                        answer(&service, service.update(update).await, client)
                    }
                    .boxed(),
                )
            }
            _ => None,
        }
    })
}

/// Lets [`crate::server_settings::get_settings`] read these settings.
pub fn own(service: &SettingsService) {
    let (path, service) = (service.path().to_path_buf(), service.clone());
    let read = move |client| read_now(&service, client);
    crate::server_settings::own(path, Box::new(read));
}

pub(super) fn read_now(service: &SettingsService, client: SettingsClient) -> Result<Value, Value> {
    let settings = service.now();
    let settings = settings.map_err(|error| on_the_wire(service, &error))?;
    encode_server_settings(&for_client(&settings, client)).ok_or_else(|| {
        let error = SettingsError::new("normalize", "The settings do not encode");
        on_the_wire(service, &error)
    })
}

/// `remoteSshDeviceHosts` over `deviceHosts`: this machine is there without a host of its own.
async fn keep_remote_hosts(patch: &mut Map<String, Value>, device_hosts: Arc<DeviceTestHost>) {
    let Some(Value::Array(hosts)) = patch.get_mut("deviceHosts") else {
        return;
    };
    if hosts.is_empty() {
        return;
    }
    let addresses = Arc::new(device_hosts.addresses().await);
    let is_local = |host: &Value| {
        let config = serde_json::from_value::<SshDeviceHostConfig>(host.clone());
        let (device_hosts, addresses) = (Arc::clone(&device_hosts), Arc::clone(&addresses));
        async move {
            match config {
                Ok(config) => is_this_machine(&device_hosts.ssh, &addresses, &config).await,
                Err(_) => false,
            }
        }
    };
    let is_ssh = |host: &Value| host["kind"] == "ssh";
    *hosts = remote_ssh_device_hosts(std::mem::take(hosts), is_ssh, is_local).await;
}

fn answer(
    service: &SettingsService,
    settings: Result<Settings, SettingsError>,
    client: SettingsClient,
) -> Result<Value, Vec<CauseReason>> {
    let settings =
        settings.map_err(|error| vec![CauseReason::Fail(on_the_wire(service, &error))])?;
    encode_server_settings(&for_client(&settings, client)).ok_or_else(|| {
        let message = "The server settings do not encode";
        vec![CauseReason::Die(json!(message))]
    })
}

/// `ServerSettingsError` without its `cause`, which no client shows.
fn on_the_wire(service: &SettingsService, error: &SettingsError) -> Value {
    let mut fields = Map::new();
    let mut set = |name: &str, value: Value| fields.insert(name.to_owned(), value);
    set("_tag", json!("ServerSettingsError"));
    set("settingsPath", json!(service.path().to_string_lossy()));
    set("operation", json!(error.operation));
    if let Some(id) = &error.provider_instance_id {
        set("providerInstanceId", json!(id));
    }
    if let Some(name) = &error.environment_variable {
        set("environmentVariable", json!(name));
    }
    fields.into()
}
