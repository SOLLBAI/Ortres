//! What `PortDiscovery` needs of this host: `/proc`, web requests, signals and the Node server.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_shared::host_process;
use reqwest::Url;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, LOCATION};
use serde_json::{Value, json};

use super::discovery::{
    AgentCommand, CommandStop, GetWebPage, GroupSignal, OtherServer, OtherServerState,
    PortDiscovery, PortDiscoveryServices, PortFiles, ShouldRunOpportunisticWork, SignalError,
    WebAnswer,
};
use crate::node_calls::NodeCalls;
use crate::process_runner;

/// What Node answers in apps/server/src/ortresd/OrtresdPortDiscovery.ts.
const SERVER_STATE: &str = "previewServerState";
const COMMAND_STOP: &str = "previewCommandStop";
const NODE_TIMEOUT: Duration = Duration::from_secs(5);

/// The scanner of this process. `node` must be the calls of the internal listener.
pub fn port_discovery(
    node: Arc<NodeCalls>,
    should_run_opportunistic_work: ShouldRunOpportunisticWork,
) -> Arc<PortDiscovery> {
    let node = Arc::new(NodeServer(node));
    Arc::new(PortDiscovery::new(services(
        node,
        should_run_opportunistic_work,
    )))
}

pub(super) fn services(
    other_server: Arc<dyn OtherServer>,
    should_run_opportunistic_work: ShouldRunOpportunisticWork,
) -> PortDiscoveryServices {
    let platform = host_process::platform();
    let environment: HashMap<String, String> = host_process::environment()
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
        .collect();
    let runner = process_runner::make(
        Arc::new(crate::process::node_child_process_spawner::NodeChildProcessSpawner::default()),
        platform,
        environment.clone(),
        None,
    );
    PortDiscoveryServices {
        platform: platform.to_owned(),
        get_web_page: get_web_page(environment.get("NODE_EXTRA_CA_CERTS").map(String::as_str)),
        environment,
        runner: Arc::new(runner),
        files: Arc::new(HostFiles),
        should_run_opportunistic_work,
        own_pids: Arc::new(|| vec![i64::from(std::process::id())]),
        other_server,
        signal_group: Arc::new(signal_process_group),
    }
}

struct HostFiles;

impl PortFiles for HostFiles {
    fn read(&self, path: &str) -> std::io::Result<String> {
        std::fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }

    fn read_dir(&self, path: &str) -> std::io::Result<Vec<String>> {
        std::fs::read_dir(path)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect()
    }

    fn read_link(&self, path: &str) -> std::io::Result<String> {
        std::fs::read_link(path).map(|target| target.to_string_lossy().into_owned())
    }
}

/// The ports `fetch` refuses ("bad port" in the Fetch standard).
const BAD_PORTS: [u16; 83] = [
    0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101,
    102, 103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427,
    465, 512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990,
    993, 995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667,
    6668, 6669, 6679, 6697, 10080,
];

/// Whether `fetch` would send a request for this URL.
pub(crate) fn is_fetchable(url: &Url) -> bool {
    let bad_port = url.port().is_some_and(|port| BAD_PORTS.contains(&port));
    !bad_port && url.username().is_empty() && url.password().is_none()
}

fn web_client(extra_certificates: Option<&str>) -> reqwest::Result<reqwest::Client> {
    let mut client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .http1_only()
        .no_proxy();
    let bundle = extra_certificates.and_then(|path| std::fs::read(path).ok());
    let certificates = bundle.and_then(|pem| reqwest::Certificate::from_pem_bundle(&pem).ok());
    for certificate in certificates.unwrap_or_default() {
        client = client.add_root_certificate(certificate);
    }
    client.build()
}

/// `httpClient.get` with `redirect: "manual"`. The body is never read.
pub fn get_web_page(extra_certificates: Option<&str>) -> GetWebPage {
    let client = web_client(extra_certificates).ok();
    Arc::new(move |url| {
        let client = client.clone();
        async move {
            let url = Url::parse(&url).ok().filter(is_fetchable)?;
            let response = client?.get(url).send().await.ok()?;
            Some(WebAnswer {
                status: response.status().as_u16(),
                location: header(response.headers(), LOCATION),
                content_type: header(response.headers(), CONTENT_TYPE),
            })
        }
        .boxed()
    })
}

fn header(headers: &HeaderMap, name: HeaderName) -> Option<String> {
    let value = headers.get(name)?;
    Some(String::from_utf8_lossy(value.as_bytes()).into_owned())
}

/// `signalProcessGroup`: `kill(0)` signals this server's group and `kill(-1)` every process the
/// user owns, so neither is ever sent.
fn signal_process_group(group: i64, signal: GroupSignal) -> Result<(), SignalError> {
    if group <= 1 {
        return Err(SignalError::NoSuchProcess);
    }
    kill_group(group, signal)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn kill_group(group: i64, signal: GroupSignal) -> Result<(), SignalError> {
    use rustix::io::Errno;
    use rustix::process::{Pid, Signal, kill_process_group};

    let signal = match signal {
        GroupSignal::Terminate => Signal::TERM,
        GroupSignal::Kill => Signal::KILL,
    };
    let group = i32::try_from(group).ok().and_then(Pid::from_raw);
    let group = group.ok_or(SignalError::NoSuchProcess)?;
    kill_process_group(group, signal).map_err(|error| match error {
        Errno::SRCH => SignalError::NoSuchProcess,
        Errno::PERM => SignalError::Failed(json!({ "name": "Error", "message": "kill EPERM" })),
        error => SignalError::Failed(json!({ "name": "Error", "message": error.to_string() })),
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn kill_group(_group: i64, _signal: GroupSignal) -> Result<(), SignalError> {
    let message = "process groups cannot be signaled on this platform";
    Err(SignalError::Failed(
        json!({ "name": "Error", "message": message }),
    ))
}

struct NodeServer(Arc<NodeCalls>);

fn read_state(answer: &Value) -> Option<OtherServerState> {
    let pids: Option<Vec<i64>> = answer
        .get("pids")?
        .as_array()?
        .iter()
        .map(Value::as_i64)
        .collect();
    let variables = answer.get("commandVariables")?.as_array()?;
    let variables: Option<Vec<String>> = variables
        .iter()
        .map(|variable| variable.as_str().map(str::to_owned))
        .collect();
    Some(OtherServerState {
        // Without Node's own id its agent CLIs would look like servers to stop.
        pids: pids.filter(|pids| !pids.is_empty())?,
        command_variables: variables?,
    })
}

impl OtherServer for NodeServer {
    fn state(&self) -> BoxFuture<'static, Option<OtherServerState>> {
        let node = Arc::clone(&self.0);
        async move {
            let answer = node.call(SERVER_STATE, Value::Null, NODE_TIMEOUT).await;
            answer.ok().as_ref().and_then(read_state)
        }
        .boxed()
    }

    fn command_stop(
        &self,
        event: CommandStop,
        commands: Vec<AgentCommand>,
    ) -> BoxFuture<'static, bool> {
        let node = Arc::clone(&self.0);
        let commands: Vec<Value> = commands
            .into_iter()
            .map(|AgentCommand { variable, command }| {
                json!({ "variable": variable, "command": command })
            })
            .collect();
        let event = match event {
            CommandStop::Stopping => "stopping",
            CommandStop::Abandoned => "abandoned",
        };
        let payload = json!({ "event": event, "commands": commands });
        async move { node.call(COMMAND_STOP, payload, NODE_TIMEOUT).await.is_ok() }.boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use crate::node_calls::test_link::FakeLink as _;
    use futures::StreamExt as _;
    use ortres_protocol::Exit;
    use pretty_assertions::assert_eq;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    #[test]
    fn never_signals_its_own_group_or_every_process() {
        for group in [i64::MIN, -1, 0, 1] {
            for signal in [GroupSignal::Terminate, GroupSignal::Kill] {
                assert_eq!(
                    signal_process_group(group, signal),
                    Err(SignalError::NoSuchProcess)
                );
            }
        }
    }

    #[test]
    fn requests_only_what_fetch_would() {
        let fetchable = |url: &str| is_fetchable(&Url::parse(url).unwrap());
        assert!(fetchable("http://localhost:3000/a"));
        assert!(fetchable("https://localhost/"));
        assert!(!fetchable("http://localhost:6000/"));
        assert!(!fetchable("http://user:pass@localhost:3000/"));
        assert!(!fetchable("http://user@localhost:3000/"));
    }

    /// Serves one request, and returns its text.
    async fn answer_once(answer: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/docs#top", listener.local_addr().unwrap());
        let served = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            socket.write_all(answer.as_bytes()).await.unwrap();
            String::from_utf8(request).unwrap()
        });
        (url, served)
    }

    #[tokio::test]
    async fn reads_the_head_of_an_answer_and_follows_no_redirect() {
        let get = get_web_page(None);
        let (url, served) = answer_once(
            "HTTP/1.1 302 Found\r\nLocation: http://192.0.2.1/\r\nContent-Type: text/html\r\nContent-Length: 0\r\n\r\n",
        )
        .await;
        let answer = get(url).await.unwrap();
        assert_eq!(answer.status, 302);
        assert_eq!(answer.location.as_deref(), Some("http://192.0.2.1/"));
        assert_eq!(answer.content_type.as_deref(), Some("text/html"));
        assert!(served.await.unwrap().starts_with("GET /docs HTTP/1.1\r\n"));
    }

    #[tokio::test]
    async fn finds_no_page_where_nothing_speaks_http() {
        let get = get_web_page(None);
        let (url, served) = answer_once("not http\r\n\r\n").await;
        assert!(get(url).await.is_none());
        served.await.unwrap();
        assert!(get("nonsense".to_owned()).await.is_none());
    }

    async fn answered(answer: Exit) -> (Option<OtherServerState>, Value) {
        let calls = Arc::<NodeCalls>::default();
        let mut requests = calls.subscribe();
        let node = NodeServer(Arc::clone(&calls));
        let (state, request) = tokio::join!(node.state(), async {
            let request = requests.next().await.unwrap().unwrap().remove(0);
            calls.answer(request["id"].as_u64().unwrap(), answer);
            request
        });
        (state, request)
    }

    #[tokio::test]
    async fn asks_node_for_its_processes_and_takes_no_partial_answer() {
        let whole = json!({ "pids": [10, 11], "commandVariables": ["COMMAND"] });
        let (state, request) = answered(Exit::Success(whole)).await;
        assert_eq!(request["tag"], "previewServerState");
        let expected = OtherServerState {
            pids: vec![10, 11],
            command_variables: vec!["COMMAND".to_owned()],
        };
        assert_eq!(state, Some(expected));
        for partial in [
            json!({ "pids": [], "commandVariables": [] }),
            json!({ "pids": [10, "x"], "commandVariables": [] }),
            json!({ "pids": [10] }),
            Value::Null,
        ] {
            assert_eq!(answered(Exit::Success(partial)).await.0, None);
        }
        assert_eq!(answered(Exit::die("no")).await.0, None);
        let unconnected = NodeServer(Arc::default());
        assert_eq!(unconnected.state().await, None);
        assert!(
            !unconnected
                .command_stop(CommandStop::Stopping, Vec::new())
                .await
        );
    }

    #[tokio::test]
    async fn tells_node_which_commands_stop() {
        let calls = Arc::<NodeCalls>::default();
        let mut requests = calls.subscribe();
        let node = NodeServer(Arc::clone(&calls));
        for (event, name) in [
            (CommandStop::Stopping, "stopping"),
            (CommandStop::Abandoned, "abandoned"),
        ] {
            let command = AgentCommand {
                variable: "COMMAND".to_owned(),
                command: "a".to_owned(),
            };
            let (told, request) = tokio::join!(node.command_stop(event, vec![command]), async {
                let request = requests.next().await.unwrap().unwrap().remove(0);
                calls.answer(request["id"].as_u64().unwrap(), Exit::Success(Value::Null));
                request
            });
            assert!(told);
            assert_eq!(request["tag"], "previewCommandStop");
            assert_eq!(
                request["payload"],
                json!({ "event": name, "commands": [{ "variable": "COMMAND", "command": "a" }] })
            );
        }
    }
}
