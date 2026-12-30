//! `/inference`, and what the drivers of linked instances get of it, on a server without Node:
//! `apps/server/src/inference/InferenceGatewayAccess.ts` over the parts of this process.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, OnceLock};

use anyhow::Context as _;
use axum::http::Method;
use axum::http::request::Parts;
use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use ortres_provider::provider_core::server_inference_gateway::{
    InferenceApiProtocol, InferenceGatewayAccess, ManagedInferenceServer, ManagedServerCredential,
    ManagedServerResolution,
};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use super::provider_answers::Providers;
use super::thread_credentials::ThreadCredentials;
use super::turn_answers::resolve_server;
use crate::git_without_node::ReadSettings;
use crate::inference::inference_gateway::request_log::record_in;
use crate::inference::inference_gateway::routing::{InferenceRouting, ReadApiKey, Snapshots};
use crate::inference::inference_gateway::upstream::send_upstream;
use crate::inference::inference_gateway::{
    GatewayParts, GatewayThreads, InferenceGateway, ROUTE_PREFIX,
};
use crate::inference::inference_host::{INFERENCE, Services};
use crate::inference::inference_server_registry::served_context_window_for_model::read_api_key;
use crate::inference_stops::{self, InferenceStops};
use crate::node_calls::NodeCalls;
use crate::orchestrator_runtime::run;
use crate::owned_tables::{OwnedTables, now_millis};
use crate::provider::codex_adapter_v2::node_host::node_gateway_access;
use crate::provider::codex_gateway::{self, CredentialLease};
use crate::provider::provider_instance_registry::ProviderInstanceRegistry;
use crate::secrets::secret_host::SECRETS;
use crate::watch_directory_replacements::AbortOnDrop;

static GATEWAY: OnceLock<Arc<InferenceGateway>> = OnceLock::new();
/// The replies that the gateway stopped, which the clients of their threads ask for.
pub static STOPS: LazyLock<Arc<InferenceStops>> =
    LazyLock::new(|| Arc::new(inference_stops::layer()));

const HARNESS_PROTOCOLS: [InferenceApiProtocol; 2] = [
    InferenceApiProtocol::ChatCompletions,
    InferenceApiProtocol::Responses,
];

/// The gateway, for a request that is one of its own. A preflight is not.
pub fn gateway_of(request: &Parts) -> Option<Arc<InferenceGateway>> {
    let is_own = request.uri.path().starts_with(ROUTE_PREFIX) && request.method != Method::OPTIONS;
    is_own.then(|| GATEWAY.get().cloned()).flatten()
}

/// The inference servers as they are now. None before they start.
pub fn snapshots() -> Snapshots {
    Arc::new(|| {
        let servers = INFERENCE.get().and_then(|host| host.current());
        let current = servers.map(|servers| servers.registry.current());
        current.unwrap_or_default()
    })
}

/// The threads that ortresd runs.
struct RunningThreads;

impl GatewayThreads for RunningThreads {
    fn shell<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Option<Value>> {
        async move {
            let threads = Arc::clone(&run::running().ok()?.runtime.threads);
            threads.get_thread_shell(thread_id).await.ok().flatten()
        }
        .boxed()
    }

    fn consumed_transfers<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Vec<Value>> {
        async move {
            let Ok(running) = run::running() else {
                return Vec::new();
            };
            let filter = ProjectionRecordFilter {
                context_transfer_statuses: Some(vec!["consumed".to_owned()]),
                ..ProjectionRecordFilter::default()
            };
            let fields = [ProjectionRecordField::ContextTransfers];
            let threads = &running.runtime.threads;
            let records = threads.get_thread_records(thread_id, &fields, filter).await;
            records.map_or_else(|_| Vec::new(), |records| records.context_transfers)
        }
        .boxed()
    }

    fn run_and_messages<'a>(
        &'a self,
        thread_id: &'a str,
        run_id: &'a str,
    ) -> BoxFuture<'a, (Vec<Value>, Vec<Value>)> {
        async move {
            let Ok(running) = run::running() else {
                return Default::default();
            };
            let filter = ProjectionRecordFilter {
                run_ids: Some(vec![run_id.to_owned()]),
                message_roles: Some(vec!["user".to_owned()]),
                ..ProjectionRecordFilter::default()
            };
            let fields = [ProjectionRecordField::Runs, ProjectionRecordField::Messages];
            let threads = &running.runtime.threads;
            let records = threads.get_thread_records(thread_id, &fields, filter).await;
            let records = records.map(|records| (records.runs, records.messages));
            records.unwrap_or_default()
        }
        .boxed()
    }
}

/// Opens `/inference`, before a thread of a linked instance starts. The linked instances follow
/// their servers for as long as what it returns lives.
pub async fn start(
    credentials: &ThreadCredentials,
    tables: &Arc<OwnedTables>,
    providers: &Providers,
) -> anyhow::Result<AbortOnDrop> {
    let host = INFERENCE.get().context("no inference servers")?;
    let servers = host.started().await;
    let servers = servers.context("the inference servers did not start")?;
    let secrets = SECRETS.get().context("no secrets")?.resolver();
    let read_api_key: ReadApiKey = Arc::new(move |config| {
        let secrets = Arc::clone(&secrets);
        async move { read_api_key(&secrets, &config).await }.boxed()
    });
    let settings = Arc::clone(&credentials.settings);
    let gateway = InferenceGateway::new(GatewayParts {
        credentials: credentials.opened().context("no thread credentials")?,
        routing: InferenceRouting::new(
            Arc::clone(&settings),
            snapshots(),
            Arc::clone(&read_api_key),
        ),
        read_api_key,
        admission: Arc::clone(&servers.admission),
        stops: Arc::clone(&STOPS),
        threads: Arc::new(RunningThreads),
        record: record_in(Arc::clone(tables)),
        upstream: send_upstream(),
        now_millis: Arc::new(now_millis),
    });
    // Only one server runs in a process.
    let _ = GATEWAY.set(gateway);
    let following = refresh_linked(servers, settings, Arc::clone(&providers.instances));
    Ok(AbortOnDrop(tokio::spawn(following)))
}

/// `layerRefreshLinkedInstances`: a harness lists the models of its server only after discovery
/// ran with its gateway.
async fn refresh_linked(
    servers: Arc<Services>,
    settings: ReadSettings,
    instances: Arc<dyn ProviderInstanceRegistry>,
) {
    let mut changes = servers.registry.stream_changes();
    let mut previous = Offers::new();
    while let Some(snapshots) = changes.next().await {
        let Some(settings) = settings().await else {
            continue;
        };
        let offers = offers_of(&settings, &snapshots);
        let linked = linked_to_changed(&settings, &previous, &offers);
        previous = offers;
        for instance_id in linked {
            if let Some(instance) = instances.get_instance(&instance_id) {
                (instance.snapshot.refresh)().await;
            }
        }
    }
}

/// What each server offers through the gateway.
type Offers = HashMap<String, Vec<Value>>;

fn offers_of(settings: &Value, snapshots: &[Value]) -> Offers {
    let ids = snapshots.iter().filter_map(|server| server["id"].as_str());
    ids.map(|id| {
        let offers = HARNESS_PROTOCOLS
            .map(|protocol| resolve_server(settings, snapshots, id, protocol.as_str()));
        (id.to_owned(), offers.into())
    })
    .collect()
}

fn linked_to_changed(settings: &Value, previous: &Offers, offers: &Offers) -> Vec<String> {
    let changed: HashSet<&str> = (offers.keys().chain(previous.keys()))
        .filter(|id| offers.get(*id) != previous.get(*id))
        .map(String::as_str)
        .collect();
    let instances = settings["providerInstances"].as_object();
    let linked = instances.into_iter().flatten().filter(|(_, instance)| {
        let server_id = instance["inferenceServerId"].as_str();
        server_id.is_some_and(|id| changed.contains(id))
    });
    linked.map(|(id, _)| id.clone()).collect()
}

/// The access of this process's drivers. [`ThreadCredentials`] answers what it asks of Node.
pub fn gateway_access(
    node: &Arc<NodeCalls>,
    credentials: &Arc<ThreadCredentials>,
) -> InferenceGatewayAccess {
    let credentials = Arc::clone(credentials);
    InferenceGatewayAccess {
        background_credential: Arc::new(move |instance_id, protocol| {
            let (credentials, instance_id) = (Arc::clone(&credentials), instance_id.to_owned());
            async move {
                credentials
                    .background_credential(&instance_id, protocol)
                    .await
            }
            .boxed()
        }),
        ..node_gateway_access(node)
    }
}

/// [`gateway_access`] as Codex asks it.
pub struct CodexGateway(pub InferenceGatewayAccess);

impl codex_gateway::InferenceGatewayAccess for CodexGateway {
    fn resolve<'a>(
        &'a self,
        instance_id: &'a str,
        protocol: InferenceApiProtocol,
    ) -> BoxFuture<'a, Option<ManagedServerResolution>> {
        (self.0.resolve)(instance_id, protocol)
    }

    fn managed_server<'a>(
        &'a self,
        instance_id: &'a str,
        protocol: InferenceApiProtocol,
    ) -> BoxFuture<'a, Option<ManagedInferenceServer>> {
        (self.0.managed_server)(instance_id, protocol)
    }

    fn background_credential<'a>(
        &'a self,
        instance_id: &'a str,
        protocol: InferenceApiProtocol,
    ) -> BoxFuture<'a, Option<(ManagedServerCredential, CredentialLease)>> {
        let issued = (self.0.background_credential)(instance_id, protocol);
        let issued = issued.map(|issued| {
            let (credential, lease) = issued?;
            Some((credential, Box::new(lease) as CredentialLease))
        });
        issued.boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "inference_access_tests.rs"]
mod tests;
