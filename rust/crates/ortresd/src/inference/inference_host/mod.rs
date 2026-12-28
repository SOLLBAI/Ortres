//! The one owner of the model servers' state: their snapshots, what image checks found
//! (`inference-image-checks.json`) and the queue for their generation slots. Node keeps none of
//! these beside it: its services pass every call here (`apps/server/src/ortresd/OrtresdInference.ts`),
//! also for the gateway, which stays in Node. Node keeps the settings and the secret providers.
//!
//! It starts with the settings Node sends first (`internal.inference.settings`).

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt as _, ready};
use serde_json::Value;
use tokio::sync::watch;

use super::inference_admission::{self, InferenceAdmission};
use super::inference_image_checks::{self, InferenceImageChecks, InferenceImageChecksServices};
use super::inference_server_registry::InferenceServerRegistry;
use super::inference_server_registry::served_context_window_for_model::{
    self as registry, InferenceServerRegistryServices,
};
use crate::background::background_policy::live_policy::LivePolicy;
use crate::device::device_service::live::node_secrets;
use crate::fetch_client::fetch_client;
use crate::forge::source_control_github::server_git_hub_rest::HttpClient;
use crate::inference_image_verdicts;
use crate::node_calls::NodeCalls;
use crate::node_settings::NodeSettings;
use crate::peer::peer_mcp_client::tokio_sleep;
use crate::usage::usage_limit_sources::GetSettings;

pub mod rpc;

/// Node's request for the settings as they are now (`OrtresdInference.ts`).
pub const READ_SETTINGS: &str = "inferenceSettings";
/// How long a call waits for the settings that start the services.
const START_WAIT: Duration = Duration::from_secs(30);

pub static INFERENCE: OnceLock<Arc<InferenceHost>> = OnceLock::new();

pub struct Services {
    pub registry: Arc<dyn InferenceServerRegistry>,
    pub admission: Arc<dyn InferenceAdmission>,
    pub checks: InferenceImageChecks,
}

pub struct InferenceHost {
    node: Arc<NodeCalls>,
    background: Arc<LivePolicy>,
    client: HttpClient,
    /// As Node last sent them.
    settings: NodeSettings,
    services: watch::Sender<Option<Arc<Services>>>,
    /// Never set. Secrets stop being read once it is, or once it is gone.
    closing: watch::Sender<bool>,
}

impl InferenceHost {
    pub fn new(node: Arc<NodeCalls>, background: Arc<LivePolicy>, client: HttpClient) -> Self {
        Self {
            settings: NodeSettings::new(Arc::clone(&node), READ_SETTINGS),
            node,
            background,
            client,
            services: watch::Sender::default(),
            closing: watch::Sender::new(false),
        }
    }

    pub fn production(node: Arc<NodeCalls>, background: Arc<LivePolicy>) -> Self {
        Self::new(node, background, fetch_client())
    }

    /// `internal.inference.settings`: the settings now, sent once Node is up and after each change.
    /// The first starts the services. `None` for a payload that is not one.
    pub fn receive_settings(&self, payload: &Value) -> Option<()> {
        let settings = payload.get("settings").filter(|value| value.is_object())?;
        let cache_dir = PathBuf::from(payload.get("cacheDir")?.as_str()?);
        self.settings.receive(settings);
        self.services.send_if_modified(|services| {
            let starts = services.is_none();
            if starts {
                *services = Some(Arc::new(self.start(cache_dir)));
            }
            starts
        });
        Some(())
    }

    fn start(&self, cache_dir: PathBuf) -> Services {
        let verdicts = inference_image_verdicts::layer(&cache_dir);
        let now_millis: Arc<dyn Fn() -> i64 + Send + Sync> =
            Arc::new(|| jiff::Timestamp::now().as_millisecond());
        let secrets = || {
            let settings = self.settings.clone();
            node_secrets(
                Arc::clone(&self.node),
                self.closing.subscribe(),
                move || settings.sent()["secretProviders"].clone(),
            )
        };
        let registry = registry::make(InferenceServerRegistryServices {
            client: Arc::clone(&self.client),
            get_settings: self.settings.newest(),
            settings_changes: self.settings.changes(),
            get_background_activity_settings: self.settings.background_activity(),
            should_run_scope_work: self.background.should_run_scope_work(),
            secrets: secrets(),
            image_verdicts: verdicts.clone(),
            now_millis: Arc::clone(&now_millis),
            sleep: tokio_sleep(),
        });
        let sent = self.settings.clone();
        // A slot must come free at once, so this never waits for Node.
        let sent_settings: GetSettings = Arc::new(move || ready(Some(sent.sent())).boxed());
        let admission = inference_admission::layer(
            sent_settings,
            Arc::clone(&registry),
            now_millis,
            tokio_sleep(),
        );
        let checks = inference_image_checks::make(InferenceImageChecksServices {
            client: Arc::clone(&self.client),
            get_settings: self.settings.newest(),
            secrets: secrets(),
            registry: Arc::clone(&registry),
            admission: Arc::clone(&admission),
            verdicts,
            sleep: tokio_sleep(),
        });
        Services {
            registry,
            admission,
            checks,
        }
    }

    pub fn current(&self) -> Option<Arc<Services>> {
        self.services.borrow().clone()
    }

    /// The services, however long they take to start.
    pub async fn when_started(&self) -> Option<Arc<Services>> {
        let mut services = self.services.subscribe();
        let started = services.wait_for(Option::is_some).await.ok()?;
        started.clone()
    }

    pub async fn started(&self) -> Option<Arc<Services>> {
        let started = tokio::time::timeout(START_WAIT, self.when_started());
        started.await.ok().flatten()
    }
}

/// `InferenceServerRegistry.refresh` for the other services of this process.
pub fn refresh(id: String) -> BoxFuture<'static, ()> {
    async move {
        if let Some(services) = INFERENCE.get().and_then(|host| host.current()) {
            services.registry.refresh(Some(&id)).await;
        }
    }
    .boxed()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod host_tests;
