//! The settings as `agentSessions.*` reads them on a server without Node: this process has the
//! secrets, so it also finds the histories of an instance whose home is saved as one.

use futures::future::BoxFuture;
use ortres_protocol::message::error_defect;
use serde_json::Value;

use super::settings::SettingsService;
use crate::project::project_service::ServerSettingsService;

pub struct HistorySettings(pub SettingsService);

impl ServerSettingsService for HistorySettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async move {
            let settings = self.0.get().await;
            settings
                .map(|settings| with_plain_homes(&settings))
                .map_err(|error| error_defect("ServerSettingsError", &error.to_string()))
        })
    }

    /// The scan changes nothing.
    fn update_settings(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async {
            let message = "The server settings could not be changed.";
            Err(error_defect("Error", message))
        })
    }
}

/// `settings` in force, with each instance in the form that the scan reads. They hold secrets, so
/// they are for finding the homes only.
pub fn with_plain_homes(settings: &Value) -> Value {
    let mut settings = settings.clone();
    let instances = settings.get_mut("providerInstances");
    let instances = instances.and_then(Value::as_object_mut);
    for instance in instances.into_iter().flat_map(|all| all.values_mut()) {
        let variables = instance.get_mut("environment");
        if let Some(variables) = variables.and_then(Value::as_array_mut) {
            // As in Node, the home that a reference names is not looked for.
            variables.retain(|variable| variable.get("secret").is_none());
            for variable in variables.iter_mut().filter_map(Value::as_object_mut) {
                variable.insert("sensitive".to_owned(), false.into());
                variable.shift_remove("valueRedacted");
            }
        }
        // The scan leaves an instance with described models to Node, and reads none of them.
        let models = instance.pointer_mut("/config/customModels");
        for model in models.and_then(Value::as_array_mut).into_iter().flatten() {
            if model["slug"].is_string() {
                *model = model["slug"].take();
            }
        }
    }
    settings
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::new_database;
    use super::*;
    use crate::server_settings_codec::patch::decode_server_patch;
    use crate::server_update_settings::Update;

    #[tokio::test]
    async fn reads_a_home_that_is_saved_as_a_secret() {
        let home = tempfile::tempdir().unwrap();
        let database = home.path().join("statev2.sqlite");
        new_database::ensure(&database, &mut |_| {}).unwrap();
        let service = SettingsService::open(home.path(), database).unwrap();
        let variable = json!({
            "name": "CLAUDE_CONFIG_DIR", "value": "/made-up/claude", "sensitive": true,
        });
        let instance = json!({
            "driver": "claudeAgent", "enabled": true, "environment": [variable], "config": {},
        });
        let patch = json!({ "providerInstances": { "claudeSecret": instance } });
        let update = Update {
            patch: decode_server_patch(&patch).unwrap(),
            instance_mutation: None,
        };
        service.update(update).await.unwrap();
        let file = std::fs::read_to_string(home.path().join("settings.json")).unwrap();
        assert!(!file.contains("made-up"));

        // After a restart too, when the file alone does not tell.
        let database = home.path().join("statev2.sqlite");
        let service = SettingsService::open(home.path(), database).unwrap();
        let settings = HistorySettings(service).get_settings().await.unwrap();
        let read = &settings["providerInstances"]["claudeSecret"]["environment"];
        assert_eq!(
            *read,
            json!([{
                "name": "CLAUDE_CONFIG_DIR", "value": "/made-up/claude", "sensitive": false,
            }])
        );
    }

    #[test]
    fn leaves_out_references_and_what_describes_a_model() {
        let settings = json!({ "providerInstances": {
            "plain": { "driver": "codex" },
            "claude": {
                "driver": "claudeAgent",
                "environment": [
                    { "name": "A", "value": "", "sensitive": true, "secret": { "provider": "p" } },
                    { "name": "B", "value": "b", "sensitive": false },
                ],
                "config": { "customModels": ["one", { "slug": "two", "name": "Two" }, {}] },
            },
        } });
        assert_eq!(
            with_plain_homes(&settings),
            json!({ "providerInstances": {
                "plain": { "driver": "codex" },
                "claude": {
                    "driver": "claudeAgent",
                    "environment": [{ "name": "B", "value": "b", "sensitive": false }],
                    "config": { "customModels": ["one", "two", {}] },
                },
            } })
        );
        assert_eq!(with_plain_homes(&json!({})), json!({}));
    }
}
