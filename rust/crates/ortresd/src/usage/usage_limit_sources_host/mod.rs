//! The one owner of the usage limits read from hubs and quota endpoints
//! (`UsageLimitSources.ts`). Node keeps none beside it and passes every call here
//! (`apps/server/src/ortresd/OrtresdUsageLimits.ts`); it keeps the settings.
//!
//! It starts with the settings Node sends first (`internal.usageLimits.settings`).

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::FutureExt as _;
use futures::stream::{self, BoxStream, StreamExt as _};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::cliproxy_api::HubApi;
use super::usage_limit_sources::{
    self, GetSettings, UsageLimitSourceConsumeResetCreditInput, UsageLimitSources,
    UsageLimitSourcesServices,
};
use crate::background::background_policy::live_policy::LivePolicy;
use crate::fetch_client::{direct_client, follow_fetch_rules};
use crate::forge::source_control_github::server_git_hub_rest::HttpClient;
use crate::methods::{HandBack, hand_back_because};
use crate::node_calls::NodeCalls;
use crate::node_settings::NodeSettings;
use crate::secrets::secret_host::SecretHost;

pub const CONSUME_RESET_CREDIT: &str = "provider.consumeResetCredit";
pub const CONSUME_SCOPE: &str = "providers:manage";

const SETTINGS: &str = "internal.usageLimits.settings";
const CURRENT: &str = "internal.usageLimits.current";
const REFRESH: &str = "internal.usageLimits.refresh";
const CONSUME: &str = "internal.usageLimits.consume";
const CHANGES: &str = "internal.usageLimits.changes";

/// Node's request for the settings as they are now.
const READ_SETTINGS: &str = "usageLimitSettings";
/// How long a call waits for the settings that start the service.
const START_WAIT: Duration = Duration::from_secs(30);

/// Node waits as long for a refresh (`REFRESH_TIMEOUT` of OrtresdUsageLimits.ts).
const REFRESH_WAIT: Duration = Duration::from_secs(2 * 60);

pub static USAGE_LIMIT_SOURCES: OnceLock<Arc<UsageLimitSourcesHost>> = OnceLock::new();

type Service = Arc<dyn UsageLimitSources>;

pub struct UsageLimitSourcesHost {
    settings: NodeSettings,
    background: Arc<LivePolicy>,
    secrets: Arc<SecretHost>,
    /// It returns a redirect as it is.
    client: HttpClient,
    service: watch::Sender<Option<Service>>,
}

impl UsageLimitSourcesHost {
    pub fn new(
        node: Arc<NodeCalls>,
        background: Arc<LivePolicy>,
        secrets: Arc<SecretHost>,
        client: HttpClient,
    ) -> Self {
        Self {
            settings: NodeSettings::new(node, READ_SETTINGS),
            background,
            secrets,
            client,
            service: watch::Sender::default(),
        }
    }

    pub fn production(
        node: Arc<NodeCalls>,
        background: Arc<LivePolicy>,
        secrets: Arc<SecretHost>,
    ) -> Self {
        Self::new(node, background, secrets, direct_client())
    }

    /// `None` for a payload that holds no settings.
    fn receive_settings(&self, payload: &Value) -> Option<()> {
        let settings = payload.get("settings").filter(|value| value.is_object())?;
        self.settings.receive(settings);
        self.service.send_if_modified(|service| {
            let starts = service.is_none();
            if starts {
                *service = Some(self.start());
            }
            starts
        });
        Some(())
    }

    fn start(&self) -> Service {
        let now_millis: Arc<dyn Fn() -> i64 + Send + Sync> =
            Arc::new(|| jiff::Timestamp::now().as_millisecond());
        let hub = follow_fetch_rules(Arc::clone(&self.client));
        usage_limit_sources::make(UsageLimitSourcesServices {
            api: Arc::new(HubApi::new(hub, Arc::clone(&now_millis))),
            get_settings: self.read_settings(),
            settings_changes: self.settings.changes(),
            get_background_activity_settings: self.settings.background_activity(),
            should_run_scope_work: self.background.should_run_scope_work(),
            client: Arc::clone(&self.client),
            secrets: self.secrets.resolver(),
            now_millis,
        })
    }

    /// Every read of a key follows one of the settings, so the providers are always known then.
    fn read_settings(&self) -> GetSettings {
        let (newest, secrets) = (self.settings.newest(), Arc::clone(&self.secrets));
        Arc::new(move || {
            let (newest, secrets) = (newest(), Arc::clone(&secrets));
            async move {
                let settings = newest.await?;
                secrets.remember(&settings["secretProviders"]);
                Some(settings)
            }
            .boxed()
        })
    }

    fn current(&self) -> Option<Service> {
        self.service.borrow().clone()
    }

    /// The service, however long it takes to start.
    async fn when_started(&self) -> Option<Service> {
        let mut service = self.service.subscribe();
        let started = service.wait_for(Option::is_some).await.ok()?;
        started.clone()
    }

    async fn started(&self) -> Result<Service, Failure> {
        let started = tokio::time::timeout(START_WAIT, self.when_started()).await;
        let started = started.ok().flatten();
        started.ok_or_else(|| Failure::Die(json!("The usage limit sources have not started")))
    }
}

/// The snapshots now, for the other services of this process. Nothing has been read before the
/// first settings, as in a service that has just started.
pub fn current_sources() -> Vec<Value> {
    let service = USAGE_LIMIT_SOURCES.get().and_then(|host| host.current());
    service.map(|service| service.current()).unwrap_or_default()
}

/// The snapshots now, then after each change. It never ends.
pub fn source_changes() -> BoxStream<'static, Vec<Value>> {
    let changes = match USAGE_LIMIT_SOURCES.get().cloned() {
        Some(host) => changes(host),
        None => stream::empty().boxed(),
    };
    changes
        .filter_map(|snapshots| async move {
            match snapshots.ok()?.into_iter().next()? {
                Value::Array(snapshots) => Some(snapshots),
                _ => None,
            }
        })
        .chain(stream::pending())
        .boxed()
}

/// Reads every source again. One that does not start or answer in time keeps what it said last.
pub async fn refresh_sources() {
    let Some(host) = USAGE_LIMIT_SOURCES.get() else {
        return;
    };
    let refresh = async {
        if let Ok(service) = host.started().await {
            service.refresh().await;
        }
    };
    if tokio::time::timeout(REFRESH_WAIT, refresh).await.is_err() {
        tracing::warn!("the usage limit sources were not read in time");
    }
}

/// `UsageLimitSourceConsumeResetCreditInput`. A request for a provider instance is not one:
/// `provider_reset_credit` answers it.
fn consume_input(payload: &Value) -> Option<UsageLimitSourceConsumeResetCreditInput> {
    if payload.get("instanceId").is_some() {
        return None;
    }
    let trimmed = |field: &str| {
        let text = js_trim(payload.get(field)?.as_str()?);
        (!text.is_empty()).then(|| text.to_owned())
    };
    Some(UsageLimitSourceConsumeResetCreditInput {
        source_id: payload.get("sourceId")?.as_str()?.to_owned(),
        account_id: trimmed("accountId")?,
        credit_id: trimmed("creditId")?,
    })
}

pub fn is_valid_consume(payload: &Value) -> bool {
    consume_input(payload).is_some()
}

fn invalid(tag: &str) -> Failure {
    Failure::Die(json!(format!("Invalid payload for {tag}")))
}

async fn consume(service: &Service, payload: &Value) -> Result<Value, Failure> {
    let input = consume_input(payload).ok_or_else(|| invalid(CONSUME_RESET_CREDIT))?;
    let consumed = service.consume_reset_credit(input).await;
    consumed.map_err(|error| match serde_json::to_value(error) {
        Ok(error) => Failure::Fail(error),
        Err(error) => Failure::Die(json!(error.to_string())),
    })
}

async fn consume_for_client(
    host: Option<&UsageLimitSourcesHost>,
    payload: &Value,
) -> Result<Value, Failure> {
    // Node waits for the service here.
    let service = host.and_then(UsageLimitSourcesHost::current);
    let service = service.ok_or_else(|| hand_back_because(HandBack::Unsupported))?;
    consume(&service, payload).await
}

/// Answers a client, whose scope the caller has checked.
pub async fn consume_here(payload: &Value) -> Result<Value, Failure> {
    let host = USAGE_LIMIT_SOURCES.get();
    consume_for_client(host.map(Arc::as_ref), payload).await
}

async fn answer(
    host: &UsageLimitSourcesHost,
    tag: &str,
    payload: &Value,
) -> Result<Value, Failure> {
    match tag {
        SETTINGS => {
            host.receive_settings(payload).ok_or_else(|| invalid(tag))?;
            Ok(Value::Null)
        }
        // Nothing has been read before the first settings, as in a service that has just started.
        CURRENT => {
            let current = host.current().map(|service| service.current());
            Ok(Value::Array(current.unwrap_or_default()))
        }
        REFRESH => {
            let service = host.started().await?;
            service.refresh().await;
            Ok(Value::Array(service.current()))
        }
        CONSUME => consume(&host.started().await?, payload).await,
        _ => Err(invalid(tag)),
    }
}

/// The snapshots now, then after each change.
fn changes(host: Arc<UsageLimitSourcesHost>) -> ChunkStream {
    let started = async move {
        match host.when_started().await {
            Some(service) => {
                let changes = service.stream_changes();
                changes
                    .map(|snapshots| Ok(vec![Value::Array(snapshots)]))
                    .boxed()
            }
            None => stream::empty().boxed(),
        }
    };
    stream::once(started).flatten().boxed()
}

fn host() -> Result<Arc<UsageLimitSourcesHost>, Failure> {
    let host = USAGE_LIMIT_SOURCES.get().cloned();
    host.ok_or_else(|| Failure::Die(json!("Usage limits are not served yet")))
}

/// What Node calls.
pub fn routes(router: Router) -> Router {
    let unary = [SETTINGS, CURRENT, REFRESH, CONSUME];
    let router = unary.into_iter().fold(router, |router, tag| {
        router.unary(tag, move |payload, _| {
            async move {
                let host = host()?;
                answer(&host, tag, &payload).await
            }
            .boxed()
        })
    });
    router.stream(CHANGES, |_, _| match host() {
        Ok(host) => changes(host),
        Err(failure) => stream::iter([Err(failure)]).boxed(),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod host_tests;
