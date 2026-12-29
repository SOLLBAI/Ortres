//! `server.refreshProviders` (apps/server/src/ws.ts). Node probes the providers it runs
//! (OrtresdProviderRefresh.ts). ortresd reads the usage limits again between Node's two steps and
//! words the answer.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use ortres_protocol::{Failure, Router};
use serde_json::{Value, json};

use crate::methods::{HandBack, hand_back_because, require_scope};
use crate::node_calls::{NodeCallError, NodeCalls};
use crate::server_providers::{Composition, ProviderList, compose, compose_for_cwd};
use crate::settings_plain::{provider_instance_id, trimmed_non_empty};
use crate::usage::usage_limit_sources_host;

pub const REFRESH_PROVIDERS: &str = "server.refreshProviders";
const PREPARE: &str = "providerRefreshPrepare";
const RUN: &str = "providerRefreshRun";
/// A probe may first install the agent, and Node sets no limit either.
const NODE_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);
const FLAGS: [&str; 9] = [
    "fresh",
    "refreshModels",
    "modelCatalogOnly",
    "reloadSecrets",
    "workspaceSnapshotsOnDemand",
    "usageLimitsCommand",
    "providerCatalogsOnDemand",
    "omitProviders",
    "machineCatalog",
];

/// Whether Node's schema accepts the input and keeps it as it is.
pub fn is_valid_input(payload: &Value) -> bool {
    let Some(fields) = payload.as_object() else {
        return false;
    };
    let kept = |name: &str, decode: fn(&Value) -> Option<String>| {
        fields
            .get(name)
            .is_none_or(|value| decode(value).as_deref() == value.as_str() && value.is_string())
    };
    kept("instanceId", provider_instance_id)
        && kept("cwd", trimmed_non_empty)
        && FLAGS
            .iter()
            .all(|flag| fields.get(*flag).is_none_or(Value::is_boolean))
}

/// Reads the usage limits again and gives them.
type Limits = Arc<dyn UsageLimits>;

pub(super) trait UsageLimits: Send + Sync {
    fn refresh(&self) -> futures::future::BoxFuture<'_, ()>;
    fn current(&self) -> Vec<Value>;
}

struct HostLimits;

impl UsageLimits for HostLimits {
    fn refresh(&self) -> futures::future::BoxFuture<'_, ()> {
        usage_limit_sources_host::refresh_sources().boxed()
    }

    fn current(&self) -> Vec<Value> {
        usage_limit_sources_host::current_sources()
    }
}

/// Hands back only what Node did not begin: a second refresh could open agent sessions again.
fn failed(error: &NodeCallError, begun: bool) -> Failure {
    match error {
        NodeCallError::NotConnected | NodeCallError::Busy if !begun => {
            hand_back_because(HandBack::NodeCall)
        }
        _ => Failure::Die(json!("The providers could not be refreshed")),
    }
}

async fn refresh(node: &NodeCalls, limits: &Limits, input: Value) -> Result<Value, Failure> {
    let flag = |name: &str| input[name] == true;
    let instance_id = input["instanceId"].as_str();
    let catalog_only = flag("modelCatalogOnly");
    let prepares =
        catalog_only || flag("refreshModels") || (flag("reloadSecrets") && instance_id.is_none());
    if prepares {
        let prepared = node.call(PREPARE, input.clone(), NODE_TIMEOUT).await;
        prepared.map_err(|error| failed(&error, false))?;
    }
    if catalog_only {
        return Ok(json!({ "providers": [] }));
    }
    if instance_id.is_none() {
        limits.refresh().await;
    }
    let ran = node.call(RUN, input.clone(), NODE_TIMEOUT).await;
    let mut answer = ran.map_err(|error| failed(&error, prepares))?;
    if let Some(error) = answer.get_mut("failed") {
        return Err(Failure::Fail(error.take()));
    }

    let one_cwd = instance_id.zip(input["cwd"].as_str());
    if flag("omitProviders") && one_cwd.is_none() {
        return Ok(json!({ "providers": [] }));
    }
    let list = ProviderList::read(&mut answer);
    let list = list.ok_or_else(|| Failure::Die(json!("Node gave no providers")))?;
    if !flag("workspaceSnapshotsOnDemand") {
        return Ok(json!({ "providers": list.providers }));
    }
    let usage_limits_command = flag("usageLimitsCommand");
    let sources = if usage_limits_command {
        limits.current()
    } else {
        Vec::new()
    };
    let providers = match one_cwd {
        Some(one) => compose_for_cwd(
            &list,
            &sources,
            one,
            usage_limits_command,
            flag("machineCatalog"),
        ),
        None => compose(
            &list,
            &sources,
            Composition {
                usage_limits_command,
                workspace_snapshots_on_demand: true,
                catalog_digests: false,
            },
        ),
    };
    Ok(json!({ "providers": providers }))
}

pub fn routes(router: Router, scopes: &Arc<Vec<String>>, node: &Arc<NodeCalls>) -> Router {
    let (scopes, node) = (Arc::clone(scopes), Arc::clone(node));
    router.unary(REFRESH_PROVIDERS, move |payload, _| {
        let allowed = require_scope(&scopes, "orchestration:read");
        let node = Arc::clone(&node);
        async move {
            allowed?;
            let limits: Limits = Arc::new(HostLimits);
            refresh(&node, &limits, payload).await
        }
        .boxed()
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "server_refresh_providers_tests.rs"]
mod tests;
