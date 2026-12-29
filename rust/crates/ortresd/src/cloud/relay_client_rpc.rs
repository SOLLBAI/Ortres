//! `cloud.getRelayClientStatus` and `cloud.installRelayClient`, as `apps/server/src/ws.ts` wires
//! them. Nothing is kept here: both read the tool directory, which the Node server installs into
//! too under the same lock.

use std::path::PathBuf;
use std::sync::Arc;

use futures::channel::mpsc;
use futures::{FutureExt as _, StreamExt as _, stream};
use ortres_protocol::Failure;
use ortres_protocol::server::{ChunkStream, Router};
use ortres_shared::js_text::js_trim;
use ortres_shared::relay_client::{
    AvailableRelayClient, CLOUDFLARED_PATH_ENV_NAME, CloudflaredRelayClientOptions, DownloadError,
    InstallServices, RelayClient, RelayClientEnvironment, RelayClientStatus,
};
use serde_json::{Value, json};

use crate::methods::{HandBack, hand_back_because, require_scope};

pub const STATUS: &str = "cloud.getRelayClientStatus";
pub const INSTALL: &str = "cloud.installRelayClient";
const STATUS_SCOPE: &str = "relay:read";
const INSTALL_SCOPE: &str = "relay:write";

pub fn is_valid_input(payload: &Value) -> bool {
    payload.is_object()
}

/// What Node resolves the relay client from. `None` until Node has sent its repaired `PATH`, or
/// when its environment cannot be rebuilt here.
pub(super) fn node_environment() -> Option<RelayClientEnvironment> {
    if ortres_shared::host_process::repaired_environment()
        .variables()
        .is_empty()
    {
        return None;
    }
    let environment = crate::usage_instances::node_environment()?;
    let windows = cfg!(windows);
    let read = |wanted: &str| {
        environment
            .iter()
            .find(|(name, _)| name == wanted || (windows && name.eq_ignore_ascii_case(wanted)))
            .map(|(_, value)| value.as_str())
    };
    Some(RelayClientEnvironment {
        executable_override: read(CLOUDFLARED_PATH_ENV_NAME)
            .map(js_trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        path: read("PATH").map(str::to_owned),
    })
}

pub(super) fn client(base_dir: &std::path::Path) -> RelayClient {
    RelayClient::new(CloudflaredRelayClientOptions {
        base_dir: base_dir.to_string_lossy().into_owned(),
        release_asset: None,
    })
}

fn available(client: &AvailableRelayClient) -> Value {
    json!({
        "status": "available",
        "executablePath": client.executable_path,
        "source": client.source.as_str(),
        "version": client.version,
    })
}

async fn status(client: &RelayClient, environment: &RelayClientEnvironment) -> Value {
    match client.resolve_in(environment).await {
        RelayClientStatus::Available {
            executable_path,
            source,
            version,
        } => available(&AvailableRelayClient {
            executable_path,
            source,
            version,
        }),
        RelayClientStatus::Missing { version } => {
            json!({ "status": "missing", "version": version })
        }
        RelayClientStatus::Unsupported {
            platform,
            arch,
            version,
        } => json!({
            "status": "unsupported",
            "platform": platform,
            "arch": arch,
            "version": version,
        }),
    }
}

/// The pinned release over HTTP, following the redirects its host answers with.
pub(super) fn download() -> Option<ortres_shared::relay_client::Download> {
    let http = ortres_provider::outbound_client::client_builder()
        .build()
        .ok()?;
    Some(Arc::new(move |url| {
        let request = http.get(url).send();
        Box::pin(async move {
            let response = request
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|_| DownloadError::Request)?;
            let body = response.bytes().await.map_err(|_| DownloadError::Body)?;
            Ok(body.to_vec())
        })
    }))
}

/// Progress, then the usable client or the contract error. Dropping the stream, as a client that
/// stops listening does, cancels the install.
fn install(
    client: RelayClient,
    environment: RelayClientEnvironment,
    services: InstallServices,
) -> ChunkStream {
    let (events, received) = mpsc::unbounded::<Result<Vec<Value>, Failure>>();
    let run = async move {
        let progress = |stage: &'static str| {
            let _ = events.unbounded_send(Ok(vec![json!({ "type": "progress", "stage": stage })]));
        };
        let installed = client.install(&environment, &services, &progress).await;
        let last = match installed {
            Ok(installed) => Ok(vec![
                json!({ "type": "complete", "status": available(&installed) }),
            ]),
            Err(error) => Err(Failure::Fail(json!({
                "_tag": "RelayClientInstallFailedError",
                "reason": error.reason.as_str(),
                "message": error.message,
            }))),
        };
        let _ = events.unbounded_send(last);
    };
    let driven = run.into_stream().filter_map(|()| std::future::ready(None));
    stream::select(received, driven).boxed()
}

fn hand_over() -> ChunkStream {
    stream::once(async { Err(hand_back_because(HandBack::Unsupported)) }).boxed()
}

/// `base_dir` is `ServerConfig.baseDir`. Under a managed policy Node keeps the installs, since it
/// is the one that knows whether the policy allows Ortres Connect.
pub fn routes(
    router: Router,
    scopes: &Arc<Vec<String>>,
    base_dir: Option<PathBuf>,
    managed_policy: bool,
) -> Router {
    let (held, base) = (scopes.clone(), base_dir.clone());
    let router = router.unary(STATUS, move |_, _| {
        let (scopes, base) = (held.clone(), base.clone());
        async move {
            require_scope(&scopes, STATUS_SCOPE)?;
            let unsupported = || hand_back_because(HandBack::Unsupported);
            let base = base.ok_or_else(unsupported)?;
            let environment = node_environment().ok_or_else(unsupported)?;
            Ok(status(&client(&base), &environment).await)
        }
        .boxed()
    });
    let scopes = scopes.clone();
    router.stream(INSTALL, move |_, _| {
        if let Err(failure) = require_scope(&scopes, INSTALL_SCOPE) {
            return stream::once(async { Err(failure) }).boxed();
        }
        let base = base_dir.as_deref().filter(|_| !managed_policy);
        match (base, node_environment(), download()) {
            (Some(base), Some(environment), Some(download)) => install(
                client(base),
                environment,
                InstallServices {
                    download,
                    process_is_alive: crate::server_runtime_state::is_process_alive,
                },
            ),
            _ => hand_over(),
        }
    })
}

#[cfg(test)]
#[path = "relay_client_rpc_tests.rs"]
mod tests;
