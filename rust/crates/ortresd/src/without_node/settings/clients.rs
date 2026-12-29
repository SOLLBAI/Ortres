//! `server.getSettings` and `server.updateSettings` (apps/server/src/ws.ts) from the settings here.
//! Their scopes are checked before they are asked for.

use futures::FutureExt as _;
use ortres_protocol::CauseReason;
use serde_json::{Map, Value, json};

use super::view::for_client;
use super::{Settings, SettingsError, SettingsService};
use crate::node_calls::AnswerHere;
use crate::server_settings::{GET_SETTINGS, SettingsClient};
use crate::server_settings_codec::encode_server_settings;
use crate::server_update_settings::{UPDATE_SETTINGS, Update};

/// For [`crate::node_calls::NodeCalls::answer_here`]; asked by [`crate::server_settings::ask_owner`].
pub fn answer_here(service: SettingsService) -> AnswerHere {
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
                let update = Update::read(&asked["input"])?;
                Some(async move { answer(&service, service.update(update).await, client) }.boxed())
            }
            _ => None,
        }
    })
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
