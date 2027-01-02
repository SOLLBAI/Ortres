//! `server.getConfig` (apps/server/src/ws.ts `loadServerConfig`). Node is asked only for what
//! lives in its memory or its process: the providers it runs, its event loop's last stall and the
//! order of `os.networkInterfaces()` (OrtresdServerConfig.ts). Nothing is written here.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::FutureExt as _;
use jiff::Timestamp;
use ortres_forge::node_calls::NodeCalls;
use ortres_protocol::{CauseReason, Failure, Router};
use ortres_store::payload_scalars::format_iso_millis;
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::agent_sessions::SettingsSource;
use crate::listen::Listen;
use crate::methods::{hand_back, require_scope};
use crate::policy::managed_policy;
use crate::project::node_projects::{NodeProjectFolders, Sources};
use crate::server_config_parts::{
    DISCOVERY_TIMEOUT, ServerInputs, ServerParts, make_parts, read_interfaces,
};
use crate::server_keybindings::KEYBINDINGS_STATE;
use crate::server_settings::{GET_SETTINGS, SettingsClient, ask_owner, get_settings};

pub const SERVER_GET_CONFIG: &str = "server.getConfig";
/// Node's answer to `OrtresdServerConfig.makeHandlers`.
const NODE_FACTS: &str = "serverConfigFacts";
const NODE_TIMEOUT: Duration = Duration::from_secs(10);

static INPUTS: OnceLock<ServerInputs> = OnceLock::new();
static PARTS: OnceCell<Arc<ServerParts>> = OnceCell::const_new();

/// Under a managed policy only Node knows the settings in force, so it keeps the config.
pub fn set_listen(listen: &Listen) {
    let (Some(facts), Some(cwd), false) =
        (&listen.server_facts, &listen.cwd, listen.managed_policy)
    else {
        return;
    };
    let _ = INPUTS.set(ServerInputs {
        host: listen.host.clone(),
        port: listen.port,
        private_network_only: listen.private_network_only,
        mtls: listen.mtls,
        state_dir: listen.state_dir.clone(),
        secrets_dir: listen.secrets_dir.clone(),
        db_path: listen.db_path.clone(),
        cwd: cwd.clone(),
        facts: facts.clone(),
    });
}

pub async fn parts() -> Option<Arc<ServerParts>> {
    let inputs = INPUTS.get()?.clone();
    let parts =
        PARTS.get_or_try_init(|| async { make_parts(inputs).await.map(Arc::new).ok_or(()) });
    parts.await.ok().map(Arc::clone)
}

/// What one connection brings to its answers.
pub struct Caller {
    pub node: Arc<NodeCalls>,
    pub settings: Arc<SettingsSource>,
    pub settings_client: SettingsClient,
    pub folders: Arc<NodeProjectFolders>,
    pub sources: Box<dyn Fn() -> Sources + Send + Sync>,
}

pub fn routes(router: Router, scopes: &Arc<Vec<String>>, caller: Arc<Caller>) -> Router {
    let scopes = Arc::clone(scopes);
    router.unary(SERVER_GET_CONFIG, move |_, _| {
        let allowed = require_scope(&scopes, "orchestration:read");
        let caller = Arc::clone(&caller);
        async move {
            allowed?;
            answer(&caller).await
        }
        .boxed()
    })
}

async fn answer(caller: &Caller) -> Result<Value, Failure> {
    let parts = parts().await.ok_or_else(hand_back)?;
    let mut facts = caller
        .node
        .call(NODE_FACTS, json!({}), NODE_TIMEOUT)
        .await
        .map_err(|_| hand_back())?;
    let interfaces = read_interfaces(&facts["networkInterfaces"]).ok_or_else(hand_back)?;
    parts.set_interfaces(interfaces);
    let providers = facts["providers"].take();
    if !providers.is_array() {
        return Err(hand_back());
    }
    let mut config = load(caller, &parts, false).await?;
    config["providers"] = providers;
    if let Some(stall) = facts.get_mut("lastEventLoopStall") {
        config["lastEventLoopStall"] = stall.take();
    }
    Ok(config)
}

/// `{ keybindings, issues }`.
pub async fn keybindings(caller: &Caller, parts: &ServerParts) -> Result<Value, Failure> {
    if let Some(answer) = caller.node.ask_here(KEYBINDINGS_STATE, &Value::Null) {
        return answer
            .await
            .map_err(|reasons| match reasons.into_iter().next() {
                Some(CauseReason::Fail(error)) => Failure::Fail(error),
                _ => hand_back(),
            });
    }
    let path = parts.state_file("keybindings.json");
    let read = move || crate::keybindings_file::read_keybindings_state(&path);
    let state = tokio::task::spawn_blocking(read).await.ok().flatten();
    let state = state.ok_or_else(hand_back)?;
    Ok(json!({ "keybindings": state.keybindings_json(), "issues": state.issues }))
}

/// The settings as this client reads them.
pub async fn settings(caller: &Caller) -> Result<Value, Failure> {
    let nothing = json!({});
    if let Some(answer) = ask_owner(&caller.node, GET_SETTINGS, &nothing, caller.settings_client) {
        return answer.await;
    }
    let (source, client) = (Arc::clone(&caller.settings), caller.settings_client);
    let read = move || get_settings(&source.path, source.managed_policy, client);
    let read = tokio::task::spawn_blocking(read).await.ok().flatten();
    read.ok_or_else(hand_back)
}

/// Every field but `providers` and `lastEventLoopStall`. With `defer`, the network discovery a
/// caller will not wait for is left out (`deferNetworkDiscovery`).
pub async fn load(
    caller: &Caller,
    parts: &Arc<ServerParts>,
    defer: bool,
) -> Result<Value, Failure> {
    let mut keybindings = keybindings(caller, parts).await?;
    let settings = settings(caller).await?;
    let (key, fingerprint) = parts.identity().await.ok_or_else(hand_back)?;
    let environment = parts.environment().await.ok_or_else(hand_back)?;
    let (scratch, projects) = caller.folders.roots(&(caller.sources)()).await?;
    let engines = crate::inference::inference_host::INFERENCE
        .get()
        .ok_or_else(hand_back)?;
    let inference = engines
        .current()
        .map(|services| services.registry.current())
        .unwrap_or_default();
    let targets = async {
        if defer {
            json!([])
        } else {
            parts.remote_open_targets(DISCOVERY_TIMEOUT).await
        }
    };
    let (editors, targets, endpoints) = tokio::join!(
        ServerParts::editor_config(DISCOVERY_TIMEOUT),
        targets,
        parts.direct_endpoints(defer, DISCOVERY_TIMEOUT)
    );
    let flags = ortres_shared::feature_flags::layer(&ortres_shared::host_process::environment());
    let hostname = tokio::task::spawn_blocking(ortres_shared::host_process::hostname)
        .await
        .map_err(|_| hand_back())?;
    let logs = parts.state_file("logs");
    let mut config = json!({
        "environment": environment,
        "auth": parts.auth,
        "cwd": parts.inputs.cwd,
        "hostname": hostname,
        "keybindingsConfigPath": parts.state_file("keybindings.json").to_string_lossy(),
        "keybindings": keybindings["keybindings"].take(),
        "issues": keybindings["issues"].take(),
        "inferenceServers": inference,
        "remoteOpenTargets": targets,
        "directEndpoints": endpoints,
        "observability": {
            "logsDirectoryPath": logs.to_string_lossy(),
            "localTracingEnabled": false,
            "otlpTracesEnabled": false,
            "otlpMetricsEnabled": false,
            "otlpLogsEnabled": false,
        },
        "transportSecurity": {
            "identityPublicKey": key,
            "identityPublicKeyFingerprint": fingerprint,
            "remoteTransportPolicy": settings.get("remoteTransportPolicy").ok_or_else(hand_back)?,
            "e2eeMode": settings.get("e2eeMode").ok_or_else(hand_back)?,
        },
        "shellResumeCompletionMarker": true,
        "shellThreadFamilies": true,
        "threadLinkMetadata": true,
        "shellOlderSettled": true,
        "threadResumeCompletionMarker": true,
        "threadSnapshotPagination": true,
        "threadFind": true,
        "threadFindProgressive": true,
        "secretProviderSettings": true,
        "secretReferences": true,
        "secretRequestReferences": true,
        "pastedSecretFiles": true,
        "featureFlags": {
            "secretProviders": flags.0.secret_providers,
            "tanstackSource": flags.0.tanstack_source,
        },
        "newProjectsRoot": projects,
        "settings": settings,
        "hostLoad": crate::resource_monitor::host_load::current_value(),
        "serverTime": format_iso_millis(Timestamp::now().as_millisecond()),
    });
    if let Some(summary) = managed_policy::in_force().and_then(|policy| policy.summary.as_ref()) {
        config["managedPolicy"] = summary.clone();
    }
    if let Some(root) = scratch {
        config["scratchWorkspaceRoot"] = json!(root);
    }
    let editors = editors.ok_or_else(hand_back)?;
    if let (Some(config), Value::Object(editors)) = (config.as_object_mut(), editors) {
        config.extend(editors);
    }
    Ok(config)
}
