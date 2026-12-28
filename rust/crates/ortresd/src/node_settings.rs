//! Settings that Node sends to a service of this process at start and after each change. Node
//! keeps them; with a managed policy it alone knows the ones in force.

use std::sync::Arc;
use std::time::Duration;

use futures::future::{FutureExt as _, ready};
use futures::stream::{BoxStream, StreamExt as _};
use ortres_shared::background_activity_settings::{
    BackgroundActivityProfile, get_background_activity_preset_settings,
};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::background::background_policy;
use crate::node_calls::NodeCalls;
use crate::usage::usage_limit_sources::GetSettings;

/// A probe waits for it, so it is short: the settings Node sent last stand in for an answer.
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct NodeSettings {
    node: Arc<NodeCalls>,
    /// Node's request for the settings as they are now.
    read: &'static str,
    sent: watch::Sender<Value>,
}

impl NodeSettings {
    pub fn new(node: Arc<NodeCalls>, read: &'static str) -> Self {
        Self {
            node,
            read,
            sent: watch::Sender::new(Value::Null),
        }
    }

    pub fn receive(&self, settings: &Value) {
        self.sent.send_replace(settings.clone());
    }

    pub fn sent(&self) -> Value {
        self.sent.borrow().clone()
    }

    /// Asks Node, because a client may read right after saving, before Node's notice of the
    /// change is here.
    pub fn newest(&self) -> GetSettings {
        let settings = self.clone();
        Arc::new(move || {
            let settings = settings.clone();
            async move {
                let answer = settings.node.call(settings.read, json!({}), TIMEOUT).await;
                match answer {
                    // Node answers null when it cannot read them.
                    Ok(newest) => newest.is_object().then_some(newest),
                    Err(_) => Some(settings.sent()),
                }
            }
            .boxed()
        })
    }

    pub fn changes(&self) -> BoxStream<'static, Value> {
        futures::stream::unfold(self.sent.subscribe(), |mut settings| async move {
            settings.changed().await.ok()?;
            let changed = settings.borrow_and_update().clone();
            Some((changed, settings))
        })
        .boxed()
    }

    /// Only `providerHealthRefreshIntervalMs`, the interval between probes.
    pub fn background_activity(&self) -> background_policy::GetSettings {
        let sent = self.sent.clone();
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
}
