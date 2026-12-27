//! `server.discoverInferenceServers` (apps/server/src/ws.ts), over `InferenceDiscovery`. It only
//! reads: the registered servers of `settings.json`, this machine's listeners, and what answers
//! at those addresses. Probes never carry a saved key.

use std::collections::HashMap;
use std::sync::Arc;

use futures::FutureExt as _;
use ortres_protocol::Failure;
use reqwest::Url;
use serde_json::Value;

use crate::forge::source_control_github::server_git_hub_rest::{
    HttpClient, direct_http_client, fetch_http_client,
};
use crate::inference::inference_discovery::{
    InferenceDiscoveryInput, InferenceDiscoveryServices, make,
};
use crate::methods::{HandBack, hand_back_because, is_untrimmed};
use crate::preview::port_scanner::live::is_fetchable;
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

/// Node's `FetchHttpClient`: redirects are followed, and no hop goes where `fetch` refuses to.
fn probe_client(transport: HttpClient) -> HttpClient {
    fetch_http_client(Arc::new(move |request| {
        if Url::parse(&request.url).is_ok_and(|url| is_fetchable(&url)) {
            transport(request)
        } else {
            futures::future::ready(Err("bad port".to_owned())).boxed()
        }
    }))
}

/// Node trusts the authorities of this file too, and the client here does not.
fn trusts_extra_authorities(environment: &HashMap<String, String>) -> bool {
    environment
        .get("NODE_EXTRA_CA_CERTS")
        .is_some_and(|path| !path.is_empty())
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
    let environment: HashMap<_, _> = crate::usage_instances::node_environment()
        .ok_or_else(unsupported)?
        .into_iter()
        .collect();
    if trusts_extra_authorities(&environment) {
        return Err(unsupported());
    }
    let read = settings_file(settings.path.clone(), settings.managed_policy);
    let settings = tokio::task::spawn_blocking(move || read())
        .await
        .ok()
        .flatten()
        .ok_or_else(unsupported)?;
    // macOS asks a program for the name.
    let hostname = tokio::task::spawn_blocking(ortres_shared::host_process::hostname)
        .await
        .map_err(|_| unsupported())?;
    let platform = ortres_shared::host_process::platform();
    let runner = Arc::new(crate::process_runner::make(
        Arc::new(NodeChildProcessSpawner::default()),
        platform,
        environment,
        None,
    ));
    let discovery = make(InferenceDiscoveryServices {
        client: probe_client(direct_http_client()),
        read_file_string: Arc::new(|path| std::fs::read_to_string(path).ok()),
        get_settings: Arc::new(move || futures::future::ready(Some(settings.clone())).boxed()),
        run_process: Arc::new(move |input| {
            let runner = runner.clone();
            async move { runner.run(input).await }.boxed()
        }),
        platform: platform.to_owned(),
        hostname,
        sleep: Arc::new(|duration| tokio::time::sleep(duration).boxed()),
    });
    Ok(discovery.discover(&input).await)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use reqwest::Method;
    use serde_json::json;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;
    use crate::forge::source_control_github::server_git_hub_rest::{HttpRequest, HttpResponse};
    use crate::process_runner::ProcessRunOutput;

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

    const SERVER: &str =
        include_str!("../../../fixtures/golden/server.discoverInferenceServers/server.json");
    const NODE_ANSWERS: &str =
        include_str!("../../../fixtures/golden/server.discoverInferenceServers/node.ndjson");

    /// The recorded fake server and `lsof`; nothing here opens a socket or starts a process.
    fn recorded_services(server: &Value) -> InferenceDiscoveryServices {
        let origin = format!("http://localhost:{}", server["port"]);
        let routes = server["routes"].clone();
        let lsof = server["lsof"].as_str().unwrap().to_owned();
        let settings = server["settings"].clone();
        InferenceDiscoveryServices {
            client: Arc::new(move |request| {
                let route = request
                    .url
                    .strip_prefix(&origin)
                    .map(|path| routes[format!("{} {path}", request.method)].clone());
                let answer = route.ok_or_else(|| "refused".to_owned()).map(|route| {
                    let body = route["body"].as_str().unwrap_or_default().to_owned();
                    HttpResponse {
                        status: route["status"].as_u64().unwrap_or(404) as u16,
                        headers: Default::default(),
                        body: Box::pin(futures::stream::iter([Ok(body.into_bytes())])),
                    }
                });
                futures::future::ready(answer).boxed()
            }),
            read_file_string: Arc::new(|_| None),
            get_settings: Arc::new(move || futures::future::ready(Some(settings.clone())).boxed()),
            run_process: Arc::new(move |_| {
                futures::future::ready(Ok(ProcessRunOutput {
                    stdout: lsof.clone(),
                    stderr: String::new(),
                    code: Some(0),
                    timed_out: false,
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: false,
                    stderr_invalid_utf8: false,
                }))
                .boxed()
            }),
            platform: "darwin".to_owned(),
            hostname: "recording-host".to_owned(),
            sleep: Arc::new(|duration| tokio::time::sleep(duration).boxed()),
        }
    }

    #[tokio::test]
    async fn answers_as_node_did_in_the_recorded_cases() {
        let server: Value = serde_json::from_str(SERVER).unwrap();
        for line in NODE_ANSWERS.lines() {
            let case: Value = serde_json::from_str(line).unwrap();
            let input = read_input(&case["payload"]).unwrap();
            let discovery = make(recorded_services(&server));
            assert_eq!(
                discovery.discover(&input).await,
                case["exit"]["ok"],
                "{}",
                case["name"]
            );
        }
    }

    /// A server on this machine whose list has moved, and the client bound to it alone.
    async fn moved_server() -> (String, HttpClient) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut received = vec![0; 4_096];
                    let read = stream.read(&mut received).await.unwrap_or_default();
                    let request = String::from_utf8_lossy(&received[..read]).into_owned();
                    let body = r#"{"data":[{"id":"qwen3"}]}"#;
                    let answer = if request.starts_with("GET /v1/models ") {
                        "HTTP/1.1 301 Moved\r\nLocation: /moved\r\nContent-Length: 0\r\n\
                         Connection: close\r\n\r\n"
                            .to_owned()
                    } else if request.starts_with("GET /moved ") {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_owned()
                    };
                    let _ = stream.write_all(answer.as_bytes()).await;
                });
            }
        });
        let allowed = origin.clone();
        let real = direct_http_client();
        let bound: HttpClient = Arc::new(move |request| {
            if request.url.starts_with(&allowed) {
                real(request)
            } else {
                futures::future::ready(Err("another server".to_owned())).boxed()
            }
        });
        (origin, bound)
    }

    #[tokio::test]
    async fn lists_a_server_whose_model_list_has_moved() {
        let (origin, bound) = moved_server().await;
        let server: Value = serde_json::from_str(SERVER).unwrap();
        let mut services = recorded_services(&server);
        services.client = probe_client(bound);
        let input = read_input(&json!({ "baseUrl": format!("{origin}/v1") })).unwrap();
        let answer = make(services).discover(&input).await;
        assert_eq!(answer["servers"][0]["baseUrl"], format!("{origin}/v1"));
        assert_eq!(answer["servers"][0]["status"], "ready");
    }

    #[tokio::test]
    async fn sends_nothing_to_a_port_fetch_refuses() {
        let sent = Arc::new(AtomicUsize::new(0));
        let counted = sent.clone();
        let client = probe_client(Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            futures::future::ready(Err("sent".to_owned())).boxed()
        }));
        for port in [2049, 5060, 6000, 10080] {
            let request = HttpRequest {
                method: Method::GET,
                url: format!("http://localhost:{port}/v1/models"),
                headers: Vec::new(),
                body: None,
            };
            assert!(client(request).await.is_err(), "{port}");
        }
        assert_eq!(sent.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn leaves_a_server_with_its_own_authorities_to_node() {
        let environment =
            |value: &str| HashMap::from([("NODE_EXTRA_CA_CERTS".to_owned(), value.to_owned())]);
        assert!(trusts_extra_authorities(&environment("/company.pem")));
        assert!(!trusts_extra_authorities(&environment("")));
        assert!(!trusts_extra_authorities(&HashMap::new()));
    }
}
