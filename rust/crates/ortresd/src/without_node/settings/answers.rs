//! What Node answers ortresd about the settings (`makeHandlers` in apps/server/src/ortresd), from
//! the service here, and the notices of a change Node sends to the parts that follow them.

use std::path::PathBuf;
use std::time::Duration;

use futures::future::{BoxFuture, ready};
use futures::stream;
use futures::{FutureExt as _, StreamExt as _};
use ortres_protocol::CauseReason;
use ortres_shared::host_process;
use ortres_shared::server_settings_pick_override_keys::resolve_background_activity;
use serde_json::{Map, Value, json};

use super::view::for_client;
use super::{Settings, SettingsError, SettingsService};
use crate::inference::inference_host::INFERENCE;
use crate::node_calls::AnswerHere;
use crate::server_settings::SettingsClient;
use crate::server_settings_codec::patch::decode_server_patch;
use crate::server_settings_codec::{
    decode_inference_server, encode_server_settings, is_instance_id,
};
use crate::server_update_settings::Update;
use crate::usage::usage_limit_sources_host::USAGE_LIMIT_SOURCES;
use crate::without_node::feeds::Events;

const RETRY: Duration = Duration::from_secs(30);

/// As a defect, which is what every failure of these requests is to ortresd.
type Answer = Result<Value, &'static str>;
type Environment = fn(&str) -> Option<String>;

const UNREADABLE: &str = "The server settings could not be read";
const UNCHANGED: &str = "The server settings could not be changed";

/// For [`crate::node_calls::NodeCalls::answer_here`].
pub fn answer_here(service: SettingsService) -> AnswerHere {
    Box::new(move |tag, payload| {
        let answer = answer(service.clone(), tag, payload, variable)?;
        let answer =
            answer.map(|answer| answer.map_err(|message| vec![CauseReason::Die(json!(message))]));
        Some(answer.boxed())
    })
}

fn variable(name: &str) -> Option<String> {
    // Windows ignores the case of a name.
    let named = |(other, value): (String, Option<String>)| {
        let same = other == name || (cfg!(windows) && other.eq_ignore_ascii_case(name));
        if same { value } else { None }
    };
    host_process::environment().into_iter().find_map(named)
}

pub(super) fn answer(
    service: SettingsService,
    tag: &str,
    payload: &Value,
    environment: Environment,
) -> Option<BoxFuture<'static, Answer>> {
    let payload = payload.clone();
    Some(match tag {
        "orchestrationSettings" => async move {
            let settings = service.get().await.map_err(|_| UNREADABLE)?;
            shown_whole(&settings).ok_or(UNREADABLE)
        }
        .boxed(),
        "orchestrationUpdateSettings" => async move {
            let patch = decode_server_patch(&payload).ok_or(UNCHANGED)?;
            let settings = update(&service, patch).await.map_err(|_| UNCHANGED)?;
            shown_whole(&settings).ok_or(UNCHANGED)
        }
        .boxed(),
        "inferenceSettings" => async move { Ok(or_null(service.get().await, inference)) }.boxed(),
        "usageLimitSettings" => {
            async move { Ok(or_null(service.get().await, usage_limits)) }.boxed()
        }
        "localEngineSettings" => {
            async move { local_engines(&service, &payload, environment).await }.boxed()
        }
        "storageCleanupSettings" => async move {
            let settings = service.get().await.map_err(|_| UNREADABLE)?;
            storage_cleanup(&settings).ok_or(UNREADABLE)
        }
        .boxed(),
        "peerLinksEnabled" => async move {
            let settings = service.get().await;
            Ok(json!(settings.is_ok_and(
                |settings| settings["linkedEnvironmentsEnabled"] == true
            )))
        }
        .boxed(),
        _ => return None,
    })
}

async fn update(
    service: &SettingsService,
    patch: Map<String, Value>,
) -> Result<Settings, SettingsError> {
    let update = Update {
        patch,
        instance_mutation: None,
    };
    service.update(update).await
}

/// Null when they cannot be read, which is not the same as none.
fn or_null(settings: Result<Settings, SettingsError>, part: fn(&Value) -> Value) -> Value {
    settings.map_or(Value::Null, |settings| part(&settings))
}

/// The `settings` feed of OrtresdHostFeeds.ts.
pub fn changes(service: &SettingsService) -> Events {
    let changes = stream::unfold(service.changes(), |mut changes| async move {
        changes.changed().await.ok()?;
        let settings = changes.borrow_and_update().clone();
        Some((settings, changes))
    });
    changes
        .filter_map(|settings| ready(settings.and_then(|settings| shown_whole(&settings))))
        .boxed()
}

fn shown_whole(settings: &Value) -> Option<Value> {
    let everything = SettingsClient {
        secret_references: true,
        http_usage_limit_sources: true,
    };
    encode_server_settings(&for_client(settings, everything))
}

fn health_refresh_interval(settings: &Value) -> Value {
    settings.as_object().map_or(Value::Null, |settings| {
        json!(resolve_background_activity(settings).provider_health_refresh_interval)
    })
}

fn inference(settings: &Value) -> Value {
    let providers = settings["secretProviders"].as_object();
    let labels: Map<String, Value> = providers
        .into_iter()
        .flatten()
        .map(|(id, provider)| {
            let label = provider.get("label");
            let label = label.map(|label| ("label".to_owned(), label.clone()));
            (id.clone(), label.into_iter().collect::<Map<_, _>>().into())
        })
        .collect();
    json!({
        "inferenceServers": settings["inferenceServers"],
        "providerHealthRefreshIntervalMs": health_refresh_interval(settings),
        "secretProviders": labels,
    })
}

fn usage_limits(settings: &Value) -> Value {
    json!({
        "usageLimitSources": settings["usageLimitSources"],
        "providerHealthRefreshIntervalMs": health_refresh_interval(settings),
        "secretProviders": settings["secretProviders"],
    })
}

/// Never the whole settings: they hold secrets.
fn storage_cleanup(settings: &Value) -> Option<Value> {
    let encoded = encode_server_settings(settings)?;
    let mut part: Map<String, Value> = [
        "storageCleanup",
        "worktreeCleanup",
        "projectSettingsOverrides",
        "autoResumeLimitedThreads",
        "snoozeLimitedThreads",
        "worktreesDirectory",
        "previousWorktreesDirectories",
    ]
    .into_iter()
    .filter_map(|key| Some((key.to_owned(), encoded.get(key)?.clone())))
    .collect();
    let projects = part.get_mut("projectSettingsOverrides")?.as_object_mut()?;
    for project in projects.values_mut() {
        project
            .as_object_mut()?
            .retain(|key, _| key == "worktreeCleanup");
    }
    Some(part.into())
}

fn without_trailing_slash(url: &Value) -> &str {
    url.as_str().unwrap_or_default().trim_end_matches('/')
}

async fn save_server(service: &SettingsService, id: String, server: Value) -> Answer {
    let mut servers = Map::new();
    servers.insert(id, server);
    let mut patch = Map::new();
    patch.insert("inferenceServers".to_owned(), servers.into());
    let saved = update(service, patch).await;
    saved.map(|_| Value::Null).map_err(|_| UNCHANGED)
}

async fn local_engines(
    service: &SettingsService,
    payload: &Value,
    environment: Environment,
) -> Answer {
    const INVALID: &str = "Invalid localEngineSettings payload";
    let id = || {
        let id = payload["id"].as_str()?.trim();
        is_instance_id(id).then(|| id.to_owned())
    };
    match payload["op"].as_str() {
        Some("add") => {
            let id = id().ok_or(INVALID)?;
            let server = decode_inference_server(&payload["server"]).ok_or(INVALID)?;
            let settings = service.get().await.map_err(|_| UNREADABLE)?;
            let address = without_trailing_slash(&server["baseUrl"]);
            let mut known = settings["inferenceServers"]
                .as_object()
                .into_iter()
                .flat_map(Map::values);
            // It appeared after the caller looked, perhaps with a key that must not be replaced.
            if known.any(|known| without_trailing_slash(&known["baseUrl"]) == address) {
                return Ok(Value::Null);
            }
            save_server(service, id, server).await
        }
        Some("enable") => {
            let id = id().ok_or(INVALID)?;
            let settings = service.get().await.ok();
            let server = settings.and_then(|all| all["inferenceServers"].get(&id).cloned());
            let Some(mut server) = server else {
                return Ok(Value::Null);
            };
            server["enabled"] = json!(true);
            save_server(service, id, server).await
        }
        Some("get") => {
            let settings = service.get().await.ok();
            let servers = settings
                .as_ref()
                .and_then(|all| all["inferenceServers"].as_object());
            let servers = servers.map(|servers| {
                let shown = |(id, server): (&String, &Value)| {
                    json!({ "id": id, "baseUrl": server["baseUrl"], "enabled": server["enabled"] })
                };
                servers.iter().map(shown).collect::<Vec<_>>()
            });
            let names = [
                "PATH",
                "JAVA_HOME",
                "__MISE_DIFF",
                "FNM_DIR",
                "FNM_MULTISHELL_PATH",
            ];
            let variables: Map<String, Value> = names
                .into_iter()
                .filter_map(|name| Some((name.to_owned(), environment(name)?.into())))
                .collect();
            Ok(json!({ "environment": variables, "inferenceServers": servers }))
        }
        _ => Err(INVALID),
    }
}

/// Tells the model servers and usage limit sources the settings now, which starts them, and after
/// each change, as `sendSettings` does. Never ends.
pub async fn tell_followers(service: SettingsService, cache_dir: PathBuf) {
    // Before the first read, so that a change during it is not missed.
    let mut changes = service.changes();
    loop {
        let settings = service.get().await;
        if let Ok(settings) = &settings {
            let models = INFERENCE.get().map(|host| {
                host.receive_settings(
                    &json!({ "cacheDir": cache_dir.to_string_lossy(), "settings": inference(settings) }),
                )
            });
            let usage = USAGE_LIMIT_SOURCES
                .get()
                .map(|host| host.receive_settings(&json!({ "settings": usage_limits(settings) })));
            if models == Some(None) || usage == Some(None) {
                tracing::warn!("a part of the server did not take the settings");
            }
        }
        tokio::select! {
            changed = changes.changed() => if changed.is_err() { return },
            () = tokio::time::sleep(RETRY), if settings.is_err() => {}
        }
    }
}
