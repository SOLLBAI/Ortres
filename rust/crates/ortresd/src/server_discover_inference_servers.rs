//! `server.discoverInferenceServers` (apps/server/src/ws.ts), over `InferenceDiscovery`. It only
//! reads: the registered servers of `settings.json`, this machine's listeners, and what answers
//! at those addresses. Probes never carry a saved key.

use std::sync::Arc;

use futures::FutureExt as _;
use ortres_protocol::Failure;
use serde_json::Value;

use crate::forge::source_control_github::server_git_hub_rest::direct_http_client;
use crate::inference::inference_discovery::{
    InferenceDiscoveryInput, InferenceDiscoveryServices, make,
};
use crate::methods::{HandBack, hand_back_because, is_untrimmed};
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::source_control::source_control_services::settings_file;

pub const DISCOVER_INFERENCE_SERVERS: &str = "server.discoverInferenceServers";

/// `InferenceDiscoveryInput`, for the payloads its decode keeps as they are.
fn read_input(payload: &Value) -> Option<InferenceDiscoveryInput> {
    let mut input = InferenceDiscoveryInput::default();
    for (key, value) in payload.as_object()? {
        let text = value
            .as_str()
            .filter(|text| !text.is_empty() && is_untrimmed(text))?
            .to_owned();
        match key.as_str() {
            "host" => input.host = Some(text),
            "baseUrl" => input.base_url = Some(text),
            _ => return None,
        }
    }
    Some(input)
}

pub fn is_valid_input(payload: &Value) -> bool {
    read_input(payload).is_some()
}

pub async fn discover(
    settings: Arc<crate::agent_sessions::SettingsSource>,
    payload: &Value,
) -> Result<Value, Failure> {
    let unsupported = || hand_back_because(HandBack::Unsupported);
    let input = read_input(payload).ok_or_else(|| hand_back_because(HandBack::Gate))?;
    // The servers are ordered by `localeCompare`.
    if !ortres_fs::collation::ported() {
        return Err(hand_back_because(HandBack::Locale));
    }
    let environment: std::collections::HashMap<_, _> = crate::usage_instances::node_environment()
        .ok_or_else(unsupported)?
        .into_iter()
        .collect();
    let read = settings_file(settings.path.clone(), settings.managed_policy);
    let settings = tokio::task::spawn_blocking(move || read())
        .await
        .ok()
        .flatten()
        .ok_or_else(unsupported)?;
    let platform = ortres_shared::host_process::platform();
    let runner = Arc::new(crate::process_runner::make(
        Arc::new(NodeChildProcessSpawner::default()),
        platform,
        environment,
        None,
    ));
    let discovery = make(InferenceDiscoveryServices {
        client: direct_http_client(),
        read_file_string: Arc::new(|path| std::fs::read_to_string(path).ok()),
        get_settings: Arc::new(move || futures::future::ready(Some(settings.clone())).boxed()),
        run_process: Arc::new(move |input| {
            let runner = runner.clone();
            async move { runner.run(input).await }.boxed()
        }),
        platform: platform.to_owned(),
        hostname: ortres_shared::host_process::hostname(),
        sleep: Arc::new(|duration| tokio::time::sleep(duration).boxed()),
    });
    Ok(discovery.discover(&input).await)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn takes_only_payloads_its_decode_keeps() {
        for payload in [
            json!({}),
            json!({ "host": "gpu" }),
            json!({ "host": "gpu", "baseUrl": "http://gpu:8000/v1" }),
        ] {
            assert!(is_valid_input(&payload), "{payload}");
        }
        for payload in [
            json!(null),
            json!({ "host": " gpu" }),
            json!({ "host": "" }),
            json!({ "host": null }),
            json!({ "other": "x" }),
        ] {
            assert!(!is_valid_input(&payload), "{payload}");
        }
    }

    // A host that cannot resolve: no server of this machine or the network is asked.
    #[tokio::test]
    async fn answers_nothing_for_a_host_that_is_not_there() {
        let folder = tempfile::tempdir().unwrap();
        let settings = Arc::new(crate::agent_sessions::SettingsSource {
            path: folder.path().join("settings.json"),
            managed_policy: false,
        });
        let answer = discover(settings, &json!({ "host": "nowhere.invalid" }))
            .await
            .unwrap();
        assert_eq!(answer["servers"], json!([]));
    }
}
