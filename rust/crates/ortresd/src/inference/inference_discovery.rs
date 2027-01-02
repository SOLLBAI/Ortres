#![allow(dead_code, clippy::type_complexity)]

//! Port of `apps/server/src/inference/InferenceDiscovery.ts`: finds model servers answering on
//! this machine or a registered host. Probes never carry a saved key.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::{BoxFuture, FutureExt as _, join_all};
use futures::stream::{self, StreamExt as _};
use indexmap::{IndexMap, IndexSet};
use ortres_provider::provider_core::server_snapshot_probe::{Sleep, timeout_option};
use ortres_shared::js_text::locale_compare;
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};

use super::inference_server_registry::served_context_window_for_model::{
    PROTOCOL_PATHS, decode_text, http_request, is_ok, rejects_only_the_body,
};
use super::inference_server_registry::{Endpoint, parse_base_url, read_model_list};
use crate::forge::source_control_github::server_git_hub_rest::HttpClient;
use crate::preview::port_scanner::{parse_lsof_listening_ports, parse_proc_net_tcp};
use crate::process_runner::{ProcessRunError, ProcessRunInput, ProcessRunOutput};
use crate::usage::usage_limit_sources::GetSettings;

/// Ollama, LM Studio, llama.cpp, vLLM, SGLang.
pub const WELL_KNOWN_PORTS: [u16; 5] = [11434, 1234, 8080, 8000, 30000];
const PROBE_TIMEOUT_MS: u64 = 1_500;
const SEARCH_DEADLINE_MS: u64 = 8_000;
const MAX_LISTENERS: usize = 48;
const MAX_CANDIDATES: usize = 80;
const MAX_BODY_BYTES: usize = 4_000_000;
const AGENT_PROTOCOLS: [&str; 2] = ["chat-completions", "responses"];
const PROC_TABLES: [&str; 2] = ["/proc/net/tcp", "/proc/net/tcp6"];
const LSOF_TIMEOUT: &str = "5 seconds";
const LOOPBACK_HOSTS: [&str; 4] = ["localhost", "127.0.0.1", "::1", "[::1]"];

/// `InferenceDiscoveryInput` (`packages/contracts`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InferenceDiscoveryInput {
    pub host: Option<String>,
    pub base_url: Option<String>,
}

/// Whether `host` names the machine this server runs on.
fn is_this_machine(host: &str, hostname: &str) -> bool {
    let lower = host.to_lowercase();
    let own = hostname.to_lowercase();
    LOOPBACK_HOSTS.contains(&lower.as_str())
        || lower == own
        || Some(lower.as_str()) == own.split('.').next()
}

/// One key per endpoint, whichever name of this machine an address uses.
fn endpoint_key(base: &str, hostname: &str) -> Option<String> {
    let url = Url::parse(base).ok()?;
    let url_hostname = url.host_str().unwrap_or_default();
    let host = if is_this_machine(url_hostname, hostname) {
        "localhost".to_owned()
    } else {
        url_hostname.to_lowercase()
    };
    let port = url
        .port()
        .unwrap_or(if url.scheme() == "https" { 443 } else { 80 });
    let path = url.path().trim_end_matches('/');
    Some(format!("{}://{host}:{port}{path}", url.scheme()))
}

/// `Candidate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub base: String,
    pub registered_server_id: Option<String>,
    /// Found only by listing this machine's listeners, so any service may be behind it.
    pub from_listener: bool,
}

/// The argument of `discoveryCandidates`.
pub struct DiscoveryCandidatesInput<'a> {
    pub host: Option<&'a str>,
    pub base_url: Option<&'a str>,
    /// Server ids and their base URLs.
    pub registered: &'a [(String, String)],
    pub listening_ports: &'a [u16],
    pub hostname: &'a str,
}

struct Candidates<'a> {
    hostname: &'a str,
    by_key: IndexMap<String, Candidate>,
}

impl Candidates<'_> {
    fn add(&mut self, base: String, registered_server_id: Option<&str>, from_listener: bool) {
        let Some(key) = endpoint_key(&base, self.hostname) else {
            return;
        };
        let registered_server_id = registered_server_id.map(str::to_owned);
        if let Some(existing) = self.by_key.get_mut(&key) {
            if existing.registered_server_id.is_none() {
                existing.registered_server_id = registered_server_id;
            }
        } else if self.by_key.len() < MAX_CANDIDATES {
            let candidate = Candidate {
                base,
                registered_server_id,
                from_listener,
            };
            self.by_key.insert(key, candidate);
        }
    }
}

/// Where to look: an address the user typed, registered servers, well-known ports and (on Linux
/// and macOS) every listening port of this machine, and well-known ports of registered hosts.
/// `host` narrows the search to one machine.
pub fn discovery_candidates(input: &DiscoveryCandidatesInput<'_>) -> Vec<Candidate> {
    let hostname = input.hostname;
    let mut candidates = Candidates {
        hostname,
        by_key: IndexMap::new(),
    };
    let target = input.host.map(str::to_lowercase);
    let target = target.as_deref();
    let searches_this_machine = target.is_none_or(|target| is_this_machine(target, hostname));
    let same_host = |host: &str| {
        target.is_none_or(|target| {
            host.to_lowercase() == target
                || (is_this_machine(host, hostname) && searches_this_machine)
        })
    };
    // The server reaches its own machine by loopback, unless a repair names it another way.
    let local_host = target
        .filter(|target| !LOOPBACK_HOSTS.contains(target) && searches_this_machine)
        .unwrap_or("localhost");

    if let Some(Endpoint::Usable { base, .. }) = input.base_url.map(parse_base_url) {
        candidates.add(base, None, false);
    }
    let mut remote_hosts: IndexSet<String> = IndexSet::new();
    for (id, base_url) in input.registered {
        let Endpoint::Usable { base, .. } = parse_base_url(base_url) else {
            continue;
        };
        let url = Url::parse(&base).ok();
        let host = url.as_ref().and_then(Url::host_str).unwrap_or_default();
        if !same_host(host) {
            continue;
        }
        if !is_this_machine(host, hostname) {
            remote_hosts.insert(host.to_owned());
        }
        candidates.add(base, Some(id), false);
    }
    if let Some(target) = target.filter(|_| !searches_this_machine) {
        remote_hosts.insert(target.to_owned());
    }
    let base_at = |host: &str, port: u16| format!("http://{host}:{port}/v1");
    if searches_this_machine {
        for port in WELL_KNOWN_PORTS {
            candidates.add(base_at(local_host, port), None, false);
        }
        for port in input.listening_ports {
            candidates.add(base_at(local_host, *port), None, true);
        }
    }
    for host in &remote_hosts {
        for port in WELL_KNOWN_PORTS {
            candidates.add(base_at(host, port), None, false);
        }
    }
    candidates.by_key.into_values().collect()
}

/// Ports this high are usually handed out by the OS to helpers, not chosen for a model server.
const EPHEMERAL_PORT_FLOOR: u16 = 32768;

/// Ready before needing a key, then servers on chosen ports, then ones not yet registered.
fn rank(server: &Value) -> u8 {
    let base_url = server["baseUrl"].as_str().unwrap_or_default();
    let port = Url::parse(base_url).ok().and_then(|url| url.port());
    let mut rank = 0;
    if server["status"] != "ready" {
        rank += 4;
    }
    if port.unwrap_or(0) >= EPHEMERAL_PORT_FLOOR {
        rank += 2;
    }
    if server.get("registeredServerId").is_some() {
        rank += 1;
    }
    rank
}

/// `ProcessRunner.run`.
pub type RunProcess = Arc<
    dyn Fn(ProcessRunInput) -> BoxFuture<'static, Result<ProcessRunOutput, ProcessRunError>>
        + Send
        + Sync,
>;

/// The services `make` takes from its context.
pub struct InferenceDiscoveryServices {
    /// `fetch_client()` on a real server.
    pub client: HttpClient,
    /// `FileSystem.readFileString`; `None` when the file cannot be read.
    pub read_file_string: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    pub get_settings: GetSettings,
    pub run_process: RunProcess,
    /// `HostProcess.Platform`.
    pub platform: String,
    /// `os.hostname()`.
    pub hostname: String,
    pub sleep: Sleep,
}

/// `InferenceDiscovery`.
pub struct InferenceDiscovery {
    services: InferenceDiscoveryServices,
}

#[derive(Default)]
struct ListeningPorts {
    searched: bool,
    ports: Vec<u16>,
}

struct Listed {
    status: u16,
    /// `None` past the cap.
    body: Option<String>,
}

/// `make`.
pub fn make(services: InferenceDiscoveryServices) -> InferenceDiscovery {
    InferenceDiscovery { services }
}

impl InferenceDiscovery {
    /// Linux lists listeners in /proc. macOS has no /proc, so lsof lists them there instead.
    async fn read_listening_ports(&self) -> Option<Vec<u16>> {
        let read_file_string = &self.services.read_file_string;
        let tables = PROC_TABLES.iter().filter_map(|path| read_file_string(path));
        let tables: Vec<String> = tables.collect();
        if !tables.is_empty() {
            let listeners = tables.iter().flat_map(|table| parse_proc_net_tcp(table));
            return Some(listeners.map(|listener| listener.port).collect());
        }
        if self.services.platform == "win32" {
            return None;
        }
        let args = ["-iTCP", "-sTCP:LISTEN", "-P", "-n", "-F", "n"];
        let listed = (self.services.run_process)(ProcessRunInput {
            command: "lsof".to_owned(),
            args: args.map(str::to_owned).to_vec(),
            cwd: None,
            spawn_cwd: None,
            timeout: Some(LSOF_TIMEOUT.to_owned()),
            env: None,
            stdin: None,
            on_stdout_chunk: None,
            on_spawn: None,
            max_output_bytes: Some(1024 * 1024),
            output_mode: None,
            truncated_marker: None,
            timeout_behavior: None,
        });
        Some(parse_lsof_listening_ports(&listed.await.ok()?.stdout))
    }

    async fn listening_ports(&self) -> ListeningPorts {
        let Some(found) = self.read_listening_ports().await else {
            return ListeningPorts::default();
        };
        let mut seen = HashSet::new();
        let mut ports: Vec<u16> = found
            .into_iter()
            .filter(|port| *port >= 1024 && seen.insert(*port))
            .collect();
        // Chosen ports first, so a busy machine's OS-assigned ones cannot crowd them out of the
        // cap.
        ports.sort_by_key(|port| (*port >= EPHEMERAL_PORT_FLOOR, *port));
        ports.truncate(MAX_LISTENERS);
        ListeningPorts {
            searched: true,
            ports,
        }
    }

    /// Reading stops at the cap, so an unrelated service answering with a large body cannot fill
    /// memory.
    async fn get(&self, url: String) -> Result<Listed, String> {
        let read = async {
            let request = http_request(url, "", None);
            let mut response = (self.services.client)(request)
                .await
                .map_err(|_| "connection refused".to_owned())?;
            let mut body = Vec::new();
            while let Some(chunk) = response.body.next().await {
                let chunk = chunk.map_err(|_| "response interrupted".to_owned())?;
                if body.len() + chunk.len() > MAX_BODY_BYTES {
                    return Ok(Listed {
                        status: response.status,
                        body: None,
                    });
                }
                body.extend_from_slice(&chunk);
            }
            Ok(Listed {
                status: response.status,
                body: Some(decode_text(&body)),
            })
        };
        timeout_option(&self.services.sleep, PROBE_TIMEOUT_MS, read)
            .await
            .unwrap_or_else(|| Err("timed out".to_owned()))
    }

    /// An empty POST costs no generation: a served route rejects it as invalid.
    async fn served(&self, url: String) -> bool {
        let request = http_request(url, "", Some("{}".to_owned()));
        let answer = (self.services.client)(request);
        let answer = timeout_option(&self.services.sleep, PROBE_TIMEOUT_MS, answer);
        matches!(answer.await, Some(Ok(response)) if rejects_only_the_body(response.status))
    }

    /// The `InferenceDiscoveredServer` at `candidate`, or why it did not answer as one.
    async fn probe(&self, candidate: &Candidate) -> Result<Option<Value>, String> {
        let base = &candidate.base;
        let listed = self.get(format!("{base}/models")).await?;
        let mut server = json!({ "baseUrl": base });
        if let Some(id) = &candidate.registered_server_id {
            server["registeredServerId"] = json!(id);
        }
        if matches!(listed.status, 401 | 403) {
            // A model server that wants a key says why in its body. An empty refusal on a port
            // found only by listing listeners is some other service, such as macOS AirPlay on
            // 5000 and 7000.
            if candidate.from_listener && listed.body.is_none_or(|body| body.is_empty()) {
                return Ok(None);
            }
            server["status"] = json!("needs-key");
            server["models"] = json!([]);
            return Ok(Some(server));
        }
        let body = listed
            .body
            .ok_or_else(|| "response was too large".to_owned())?;
        if !is_ok(listed.status) {
            return Err(format!("HTTP {}", listed.status));
        }
        let list = read_model_list(&body)
            .filter(|list| !list.models.is_empty())
            .ok_or_else(|| "not a model server".to_owned())?;
        let checks = PROTOCOL_PATHS
            .into_iter()
            .filter(|(protocol, _)| AGENT_PROTOCOLS.contains(protocol))
            .map(|(protocol, path)| async move {
                let served = self.served(format!("{base}/{path}"));
                served.await.then_some(protocol)
            });
        let protocols: Vec<&str> = join_all(checks).await.into_iter().flatten().collect();
        server["status"] = json!("ready");
        server["models"] = Value::Array(list.models);
        if let Some(engine) = list.engine {
            server["engine"] = json!(engine);
        }
        if !protocols.is_empty() {
            server["apiProtocols"] = json!(protocols);
        }
        Ok(Some(server))
    }

    /// `discover`: an `InferenceDiscoveryResult`.
    pub async fn discover(&self, input: &InferenceDiscoveryInput) -> Value {
        let settings = (self.services.get_settings)().await;
        let servers = settings
            .as_ref()
            .and_then(|settings| settings.get("inferenceServers")?.as_object());
        let registered: Vec<(String, String)> = servers
            .into_iter()
            .flatten()
            .filter_map(|(id, config)| {
                let base_url = config.get("baseUrl")?.as_str()?;
                Some((id.clone(), base_url.to_owned()))
            })
            .collect();
        let hostname = &self.services.hostname;
        let host = input.host.as_deref();
        let listeners = if host.is_none_or(|host| is_this_machine(host, hostname)) {
            self.listening_ports().await
        } else {
            ListeningPorts::default()
        };
        // Addresses the user configured or typed are worth an error when they do not answer;
        // speculative ports from the listener scan are only ignored.
        let requested: HashSet<String> =
            input
                .base_url
                .as_deref()
                .and_then(|base_url| match parse_base_url(base_url) {
                    Endpoint::Usable { base, .. } => endpoint_key(&base, hostname),
                    Endpoint::Refused { .. } => None,
                })
                .into_iter()
                .chain(registered.iter().filter_map(|(_, base_url)| {
                    match parse_base_url(base_url) {
                        Endpoint::Usable { base, .. } => endpoint_key(&base, hostname),
                        Endpoint::Refused { .. } => None,
                    }
                }))
                .collect();
        let candidates = discovery_candidates(&DiscoveryCandidatesInput {
            host,
            base_url: input.base_url.as_deref(),
            registered: &registered,
            listening_ports: &listeners.ports,
            hostname,
        });
        let found: Mutex<Vec<Value>> = Mutex::default();
        let failures: Mutex<Vec<Value>> = Mutex::default();
        let probes: Vec<BoxFuture<'_, ()>> = candidates
            .iter()
            .map(|candidate| {
                async {
                    match self.probe(candidate).await {
                        Ok(Some(server)) => {
                            let mut found = found.lock().unwrap_or_else(PoisonError::into_inner);
                            found.push(server);
                        }
                        Ok(None) => {}
                        Err(reason) => {
                            let key = endpoint_key(&candidate.base, hostname).unwrap_or_default();
                            if !candidate.from_listener && requested.contains(&key) {
                                let mut failures =
                                    failures.lock().unwrap_or_else(PoisonError::into_inner);
                                failures.push(json!({
                                    "baseUrl": candidate.base,
                                    "reason": reason,
                                }));
                            }
                        }
                    }
                }
                .boxed()
            })
            .collect();
        let search = stream::iter(probes).for_each_concurrent(16, |probe| probe);
        // A slow host cannot hold the answer back; whatever answered by the deadline is shown.
        let _ = timeout_option(&self.services.sleep, SEARCH_DEADLINE_MS, search).await;
        let mut servers = found.into_inner().unwrap_or_else(PoisonError::into_inner);
        servers.sort_by(|left, right| {
            let base_url = |server: &Value| -> String {
                server["baseUrl"].as_str().unwrap_or_default().to_owned()
            };
            rank(left)
                .cmp(&rank(right))
                .then_with(|| locale_compare(&base_url(left), &base_url(right)))
        });
        let mut failures = failures
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        failures.sort_by(|left, right| {
            locale_compare(
                left["baseUrl"].as_str().unwrap_or_default(),
                right["baseUrl"].as_str().unwrap_or_default(),
            )
        });
        let mut result = json!({
            "servers": servers,
            "searchedListeningPorts": listeners.searched,
        });
        if !failures.is_empty() {
            result["failures"] = json!(failures);
        }
        result
    }
}

#[cfg(test)]
#[path = "inference_discovery_tests.rs"]
mod inference_discovery_tests;
