//! A provider's program that npm installed can be a script, which needs a Node of the user's own, as
//! the SDKs of Cursor and Muse do. Without one it ends before it says anything of use, so the
//! status, the threads and the generated texts say it here.

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use ortres_provider::claude_launch::lacks_its_node;
use ortres_provider::provider_acp::server_adapter::acp_driver_services::provider_instance_variables;
use ortres_provider::provider_core::server_instance_environment::merge_provider_instance_environment;
use ortres_provider::provider_core::server_text_generation_operations::{
    ProviderTextGeneration, Request, Runner,
};
use ortres_provider::provider_muse::server_adapter::MUSE_PROVIDER;
use ortres_shared::host_process;
use serde_json::{Value, json};

use super::js_helper::{JsHelper, Sdk};
use crate::provider::built_in_drivers::BuiltInDriverMembers;
use crate::provider::errors::ProviderDriverError;
use crate::provider::provider_instance_registry::{
    AnyProviderDriver, ManagedServerProvider, ProviderDriverCreateInput, ProviderInstance, Scope,
    ServerProvider, SnapshotEffect,
};
use crate::provider::session_members::MissingNode;
use crate::settings_secret_value::SecretReferenceField;

/// `environment` is what the instances of `drivers` start their programs with.
pub fn saying_what_needs_node(
    drivers: Vec<Arc<dyn AnyProviderDriver>>,
    environment: HashMap<String, String>,
    home: &str,
    js_helper: &Arc<JsHelper>,
) -> Vec<Arc<dyn AnyProviderDriver>> {
    let environment = Arc::new(environment);
    let saying = drivers.into_iter().map(|driver| {
        Arc::new(SaysWhatNeedsNode {
            driver,
            environment: Arc::clone(&environment),
            home: home.to_owned(),
            js_helper: Arc::clone(js_helper),
        }) as Arc<dyn AnyProviderDriver>
    });
    saying.collect()
}

struct SaysWhatNeedsNode {
    driver: Arc<dyn AnyProviderDriver>,
    environment: Arc<HashMap<String, String>>,
    home: String,
    js_helper: Arc<JsHelper>,
}

impl SaysWhatNeedsNode {
    fn sdk(&self) -> Option<Sdk> {
        Sdk::named(self.driver.driver_kind())
    }

    /// `None` for an instance that starts no program of the user's.
    fn missing_node(&self, input: &ProviderDriverCreateInput) -> Option<MissingNode> {
        if let Some(sdk) = self.sdk() {
            return Some(self.js_helper.missing_node(sdk));
        }
        let config = |field: &str| input.config[field].as_str().unwrap_or_default();
        let program = config("binaryPath").to_owned();
        if program.is_empty() || config("setupMode") == "managed" || !config("serverUrl").is_empty()
        {
            return None;
        }
        let environment = Arc::new(merge_provider_instance_environment(
            Some(&provider_instance_variables(&input.environment)),
            &self.environment,
            &self.home,
            host_process::platform(),
        ));
        Some(Arc::new(move || {
            let (program, environment) = (program.clone(), Arc::clone(&environment));
            // It looks for both programs on the disk.
            let looked = tokio::task::spawn_blocking(move || {
                lacks_its_node(&program, &environment).then(|| refusal(&program))
            });
            async move { looked.await.unwrap_or_default() }.boxed()
        }))
    }
}

pub(super) fn refusal(program: &str) -> String {
    format!(
        "`{program}` is a script that runs in Node.js, and node is not on PATH. Install Node.js or a native version of this program, then retry."
    )
}

impl AnyProviderDriver for SaysWhatNeedsNode {
    fn driver_kind(&self) -> &str {
        self.driver.driver_kind()
    }

    fn secret_reference_fields(&self) -> &[SecretReferenceField] {
        self.driver.secret_reference_fields()
    }

    fn decode_config(&self, config: &Value) -> Result<Value, String> {
        self.driver.decode_config(config)
    }

    fn default_config(&self) -> Value {
        self.driver.default_config()
    }

    fn create(
        &self,
        input: ProviderDriverCreateInput,
        scope: Scope,
    ) -> BoxFuture<'_, Result<ProviderInstance, ProviderDriverError>> {
        async move {
            let missing = self.missing_node(&input);
            let mut instance = self.driver.create(input, scope).await?;
            let Some(missing) = missing else {
                return Ok(instance);
            };
            let members = Arc::get_mut(&mut instance.driver_members);
            if let Some(members) =
                members.and_then(|members| members.downcast_mut::<BuiltInDriverMembers>())
            {
                members.sessions.missing_node = Some(Arc::clone(&missing));
                members.text_generation = explained_texts(&members.text_generation, &missing);
            }
            // The status of Cursor comes from its web API, without Node.
            if self.sdk() == Some(Sdk::Cursor) {
                return Ok(instance);
            }
            instance.snapshot = explained_snapshots(instance.snapshot, &missing);
            if let Some(read) = instance.snapshot_for_cwd {
                instance.snapshot_for_cwd = Some(Arc::new(move |cwd: &str| {
                    let (snapshot, missing) = (read(cwd), Arc::clone(&missing));
                    async move { Ok(explained(snapshot.await?, missing).await) }.boxed()
                }));
            }
            Ok(instance)
        }
        .boxed()
    }
}

/// A failed text with the reason, where a missing Node is the reason.
fn explained_texts(
    texts: &ProviderTextGeneration,
    missing: &MissingNode,
) -> Arc<ProviderTextGeneration> {
    let missing = Arc::clone(missing);
    Arc::new(texts.map_runner(|run| -> Runner {
        Arc::new(move |request: Request| {
            let (written, missing) = (run(request), Arc::clone(&missing));
            Box::pin(async move {
                let mut failure = match written.await {
                    Ok(text) => return Ok(text),
                    Err(failure) => failure,
                };
                if let Some(refusal) = missing().await {
                    failure.detail = refusal;
                }
                Err(failure)
            })
        })
    }))
}

/// A failed status with the reason, where a missing Node is the reason.
async fn explained(mut snapshot: ServerProvider, missing: MissingNode) -> ServerProvider {
    // Where Muse is missing too, its own status says what to install first.
    let is_there = snapshot["driver"] != MUSE_PROVIDER || snapshot["installed"] == true;
    if snapshot["status"] == "error"
        && is_there
        && let Some(refusal) = missing().await
    {
        snapshot["installed"] = json!(true);
        snapshot["message"] = json!(refusal);
    }
    snapshot
}

fn explained_effect(effect: SnapshotEffect, missing: &MissingNode) -> SnapshotEffect {
    let missing = Arc::clone(missing);
    Arc::new(move || {
        let (snapshot, missing) = (effect(), Arc::clone(&missing));
        async move { explained(snapshot.await, missing).await }.boxed()
    })
}

fn explained_snapshots(
    snapshot: ManagedServerProvider,
    missing: &MissingNode,
) -> ManagedServerProvider {
    let (changes, of_changes) = (snapshot.stream_changes, Arc::clone(missing));
    ManagedServerProvider {
        get_snapshot: explained_effect(snapshot.get_snapshot, missing),
        refresh: explained_effect(snapshot.refresh, missing),
        stream_changes: Arc::new(move || {
            let missing = Arc::clone(&of_changes);
            changes()
                .then(move |snapshot| explained(snapshot, Arc::clone(&missing)))
                .boxed()
        }),
        ..snapshot
    }
}

#[cfg(test)]
#[path = "node_scripts_tests.rs"]
pub(super) mod tests;
