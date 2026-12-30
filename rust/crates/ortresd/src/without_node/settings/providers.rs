//! The settings as the provider instance registry reads and follows them.

use futures::future::{BoxFuture, FutureExt as _};
use futures::stream::{self, BoxStream, StreamExt as _};
use serde_json::{Map, Value, json};

use super::SettingsService;
use crate::provider::provider_instance_registry_hydration::{
    ProviderInstanceUpsert, ServerSettingsService,
};
use crate::server_update_settings::Update;

impl ServerSettingsService for SettingsService {
    fn get_settings(&self) -> BoxFuture<'_, Result<Value, String>> {
        async move {
            let settings = self.get().await.map_err(|error| error.to_string())?;
            Ok(Value::clone(&settings))
        }
        .boxed()
    }

    fn update_provider_instance(
        &self,
        update: ProviderInstanceUpsert,
    ) -> BoxFuture<'_, Result<(), String>> {
        let update = Update {
            patch: Map::new(),
            instance_mutation: Some(json!({
                "operation": "upsert",
                "instanceId": update.instance_id,
                "instance": update.instance,
            })),
        };
        async move {
            let updated = self.update(update).await;
            updated.map(drop).map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn subscribe_changes(&self) -> BoxFuture<'_, BoxStream<'static, ()>> {
        let changes = stream::unfold(self.changes(), |mut changes| async move {
            changes.changed().await.ok()?;
            Some(((), changes))
        });
        std::future::ready(changes.boxed()).boxed()
    }

    fn managed_policy(&self) -> Option<Value> {
        self.managed_policy_summary()
    }
}
