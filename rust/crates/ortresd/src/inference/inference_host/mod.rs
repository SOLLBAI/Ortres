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
use futures::stream::{BoxStream, StreamExt as _};
use ortres_shared::background_activity_settings::{
    BackgroundActivityProfile, get_background_activity_preset_settings,
};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::inference_admission::{self, InferenceAdmission};
use super::inference_image_checks::{self, InferenceImageChecks, InferenceImageChecksServices};
use super::inference_server_registry::InferenceServerRegistry;
use super::inference_server_registry::served_context_window_for_model::{
    self as registry, InferenceServerRegistryServices,
};
use crate::background::background_policy::live_policy::LivePolicy;
use crate::device::device_service::live::node_secrets;
use crate::forge::source_control_github::server_git_hub_rest::{
    HttpClient, direct_http_client, fetch_http_client,
};
use crate::inference_image_verdicts;
use crate::node_calls::NodeCalls;
use crate::peer::peer_mcp_client::tokio_sleep;
use crate::usage::usage_limit_sources::GetSettings;

pub mod rpc;

/// Node's request for the settings as they are now (`OrtresdInference.ts`).
pub const READ_SETTINGS: &str = "inferenceSettings";
/// A probe waits for it, so it is short: the settings Node sent last stand in for an answer.
const SETTINGS_TIMEOUT: Duration = Duration::from_secs(5);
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
    settings: watch::Sender<Value>,
    services: watch::Sender<Option<Arc<Services>>>,
    /// Never set. Secrets stop being read once it is, or once it is gone.
    closing: watch::Sender<bool>,
}

impl InferenceHost {
    pub fn new(node: Arc<NodeCalls>, background: Arc<LivePolicy>, client: HttpClient) -> Self {
        Self {
            node,
            background,
            client,
            settings: watch::Sender::new(Value::Null),
            services: watch::Sender::default(),
            closing: watch::Sender::new(false),
        }
    }

    pub fn production(node: Arc<NodeCalls>, background: Arc<LivePolicy>) -> Self {
        Self::new(node, background, fetch_http_client(direct_http_client()))
    }

    /// `internal.inference.settings`: the settings now, sent once Node is up and after each change.
    /// The first starts the services. `None` for a payload that is not one.
    pub fn receive_settings(&self, payload: &Value) -> Option<()> {
        let settings = payload.get("settings").filter(|value| value.is_object())?;
        let cache_dir = PathBuf::from(payload.get("cacheDir")?.as_str()?);
        self.settings.send_replace(settings.clone());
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
                move || settings.borrow()["secretProviders"].clone(),
            )
        };
        let registry = registry::make(InferenceServerRegistryServices {
            client: Arc::clone(&self.client),
            get_settings: self.read_settings(),
            settings_changes: self.settings_changes(),
            get_background_activity_settings: self.background_activity_settings(),
            should_run_scope_work: self.background.should_run_scope_work(),
            secrets: secrets(),
            image_verdicts: verdicts.clone(),
            now_millis: Arc::clone(&now_millis),
            sleep: tokio_sleep(),
        });
        let sent = self.settings.clone();
        // A slot must come free at once, so this never waits for Node.
        let sent_settings: GetSettings =
            Arc::new(move || ready(Some(sent.borrow().clone())).boxed());
        let admission = inference_admission::layer(
            sent_settings,
            Arc::clone(&registry),
            now_millis,
            tokio_sleep(),
        );
        let checks = inference_image_checks::make(InferenceImageChecksServices {
            client: Arc::clone(&self.client),
            get_settings: self.read_settings(),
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

    /// Asks Node, because a client may probe a server right after saving it, before Node's notice
    /// of the change is here.
    fn read_settings(&self) -> GetSettings {
        let (node, sent) = (Arc::clone(&self.node), self.settings.clone());
        Arc::new(move || {
            let (node, sent) = (Arc::clone(&node), sent.clone());
            async move {
                match node.call(READ_SETTINGS, json!({}), SETTINGS_TIMEOUT).await {
                    // Node answers null when it cannot read them.
                    Ok(settings) => settings.is_object().then_some(settings),
                    Err(_) => Some(sent.borrow().clone()),
                }
            }
            .boxed()
        })
    }

    fn settings_changes(&self) -> BoxStream<'static, Value> {
        let changes =
            futures::stream::unfold(self.settings.subscribe(), |mut settings| async move {
                settings.changed().await.ok()?;
                let changed = settings.borrow_and_update().clone();
                Some((changed, settings))
            });
        changes.boxed()
    }

    /// Only the interval between probes, which is all the registry reads of them.
    fn background_activity_settings(&self) -> crate::background::background_policy::GetSettings {
        let sent = self.settings.clone();
        Arc::new(move || {
            let interval = sent.borrow()["providerHealthRefreshIntervalMs"].as_f64();
            let settings = interval.map(|interval| {
                let mut settings =
                    get_background_activity_preset_settings(BackgroundActivityProfile::Balanced);
                settings.provider_health_refresh_interval = interval;
                settings
            });
            ready(settings).boxed()
        })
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
